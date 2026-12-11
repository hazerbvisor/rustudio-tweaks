//! Laying out and drawing one GUI's objects into canvas-space shapes.

use egui::epaint::TextShape;
use egui::epaint::text::{GlyphOutline, OutlineJoin};
use egui::text::{Fonts, LayoutJob, TextFormat};
use egui::{FontId, Shape, Stroke};
use rustudio_core::time::{Duration, Instant};

use super::*;
use rustudio_core::mech;

fn safe_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(mech::GUI_MIN_FONT_SIZE, 2048.0)
    } else {
        mech::GUI_MIN_FONT_SIZE
    }
}

pub(super) fn constrain_font_size(size: f32, min: f32, max: f32) -> f32 {
    let min = safe_font_size(min);
    size.clamp(min, safe_font_size(max).max(min))
}

/// Measures TextScaled against a canvas without laying out the same
/// single-line text again at every projected BillboardGui width.
#[derive(Default)]
pub(super) struct TextFitCache {
    sizes: TextMemo<(LayoutJob, FitSearch), 4096>,
    wrapped: TextMemo<(LayoutJob, egui::Vec2, bool), 4096>,
    unwrapped: rustc_hash::FxHashMap<u64, UnwrappedProbes>,
    probe_fonts: Option<Fonts>,
    /// The probe fonts being made on another thread (live runs: parsing every
    /// face is tens of millions of instructions, after each font change).
    probe_building: Option<std::sync::mpsc::Receiver<Fonts>>,
    probe_frame: Option<u64>,
    galleys: TextMemo<Arc<egui::Galley>, 1024>,
    // Each object's last drawn text, drawn again while its new size or
    // layout waits for a later frame's budget.
    drawn: rustc_hash::FxHashMap<Ref, Arc<egui::Galley>>,
    frame: Option<u64>,
    ppp: u32,
    // Reserve time for HUD text even when world signs fill their budget.
    spent: [Duration; 2],
    screen: bool,
    budgeted: bool,
    deferred: u64,
}

#[derive(Clone, Copy)]
enum FitSearch {
    Pending { lo: f32, hi: f32, step: u8 },
    Ready(f32),
}

struct UnwrappedProbes {
    style: LayoutJob,
    sizes: rustc_hash::FxHashMap<u32, (egui::Vec2, f32)>,
}

// Replace a single entry on collision to bound cache memory and avoid
// recurring full-cache clears during a camera sweep through new canvas sizes.
struct TextMemo<T, const N: usize>(Vec<Option<(u64, T)>>);

impl<T, const N: usize> Default for TextMemo<T, N> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T, const N: usize> TextMemo<T, N> {
    fn get(&self, key: u64) -> Option<&T> {
        let (stored, value) = self.0.get(key as usize % N)?.as_ref()?;
        (*stored == key).then_some(value)
    }

    fn insert(&mut self, key: u64, value: T) {
        if self.0.is_empty() {
            self.0.resize_with(N, || None);
        }
        self.0[key as usize % N] = Some((key, value));
    }
}

fn text_job_hash(job: &LayoutJob, extra: impl std::hash::Hash) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    job.hash(&mut h);
    extra.hash(&mut h);
    h.finish()
}

fn single_line_ascii(text: &str) -> bool {
    text.bytes().all(|byte| byte == b' ' || byte.is_ascii_graphic())
}

/// Whether epaint had to split a single word across rows because it exceeded
/// `max_width` (Roblox `TextScaled` shrinks the font size rather than breaking
/// a word mid-word).
pub(super) fn has_mid_word_break(galley: &egui::Galley) -> bool {
    galley.rows.windows(2).any(|w| {
        if w[0].ends_with_newline {
            return false;
        }
        let last = w[0].row.glyphs.last().map(|g| g.chr);
        let first = w[1].row.glyphs.first().map(|g| g.chr);
        match (last, first) {
            (Some(a), Some(b)) => !a.is_whitespace() && !b.is_whitespace() && !matches!(a, '-' | '/'),
            _ => false,
        }
    })
}

/// Trial text sizes do not use the displayed atlas. Reuse the identical
/// Roblox fallback faces so an atlas reset only parses each file once.
fn probe_font_definitions(mut definitions: egui::FontDefinitions) -> egui::FontDefinitions {
    for names in definitions.families.values_mut() {
        for name in names {
            if !name.starts_with("rbx:") {
                continue;
            }
            let Some((_, index)) = name.rsplit_once("+fallback") else { continue };
            let shared = format!("rbx:probe-fallback-{index}");
            if let Some(data) = definitions.font_data.remove(name) {
                definitions.font_data.entry(shared.clone()).or_insert(data);
            }
            *name = shared;
        }
    }
    definitions
}

impl TextFitCache {
    pub(super) fn begin_frame(&mut self, ctx: &egui::Context, budgeted: bool) {
        let frame = ctx.cumulative_frame_nr();
        let ppp = ctx.pixels_per_point().to_bits();
        if self.ppp != 0 && self.ppp != ppp {
            *self = Self::default();
        }
        if self.frame == Some(frame) && self.ppp == ppp {
            return;
        }
        if let Some(fonts) = &self.probe_fonts {
            let options = ctx.fonts(|fonts| fonts.options().clone());
            if fonts.options() != &options {
                *self = Self::default();
            }
        }
        self.frame = Some(frame);
        self.ppp = ppp;
        self.spent = [Duration::ZERO; 2];
        self.budgeted = budgeted;
    }

    pub(super) fn set_screen(&mut self, screen: bool) {
        self.screen = screen;
    }

    pub(super) fn take_deferred(&mut self) -> u64 {
        std::mem::take(&mut self.deferred)
    }

    fn can_start_work(&mut self) -> bool {
        let limit = Duration::from_millis(if self.screen { 2 } else { 4 });
        if self.budgeted && self.spent[usize::from(self.screen)] >= limit {
            self.deferred += 1;
            return false;
        }
        true
    }

    fn finish_work(&mut self, start: Instant) {
        self.spent[usize::from(self.screen)] += start.elapsed();
    }

    fn probe(&mut self, ctx: &egui::Context, job: LayoutJob) -> Option<Arc<egui::Galley>> {
        let start = self.can_start_work().then(Instant::now)?;
        // TextScaled tries fractional sizes that never get painted. Keep
        // their glyphs away from the uploaded atlas and its world-GUI mips.
        if self.probe_fonts.is_none() {
            let make = |options, definitions| {
                let mut probe = Fonts::new(options, probe_font_definitions(definitions));
                // Only their sizes are read: no glyphs are rasterized.
                probe.set_measure_only(true);
                probe
            };
            if let Some(rx) = &self.probe_building {
                match rx.try_recv() {
                    Ok(fonts) => self.probe_fonts = Some(fonts),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => self.probe_building = None,
                    Err(std::sync::mpsc::TryRecvError::Empty) if self.budgeted => {
                        self.deferred += 1;
                        return None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        let _p = rustudio_core::bench::scope("gui_text_probe_wait");
                        self.probe_fonts = rx.recv().ok();
                    }
                }
                if self.probe_fonts.is_some() {
                    self.probe_building = None;
                }
            } else if self.budgeted && !cfg!(target_arch = "wasm32") {
                // (made off the main thread; fitting waits for it like text
                // over the frame's budget does)
                let (options, definitions) = ctx.fonts(|f| (f.options().clone(), f.definitions().clone()));
                let (tx, rx) = std::sync::mpsc::channel();
                let repaint = ctx.clone();
                let spawned = std::thread::Builder::new().name("gui-probe-fonts".into()).spawn(move || {
                    let _ = tx.send(make(options, definitions));
                    repaint.request_repaint();
                });
                if spawned.is_ok() {
                    self.probe_building = Some(rx);
                    self.deferred += 1;
                    return None;
                }
            }
            if self.probe_fonts.is_none() {
                let _p = rustudio_core::bench::scope("gui_text_probe_init");
                self.probe_fonts = Some(ctx.fonts(|f| make(f.options().clone(), f.definitions().clone())));
            }
        }
        let fonts = self.probe_fonts.as_mut().expect("probe fonts");
        if self.probe_frame != self.frame || fonts.font_atlas_fill_ratio() > 0.8 {
            let _p = rustudio_core::bench::scope("gui_text_probe_pass");
            fonts.begin_pass(fonts.options().clone());
            self.probe_frame = self.frame;
        }
        let galley = fonts.with_pixels_per_point(ctx.pixels_per_point()).layout_job(job);
        self.finish_work(start);
        Some(galley)
    }

    fn layout(&mut self, ctx: &egui::Context, mut job: LayoutJob) -> Option<Arc<egui::Galley>> {
        // epaint normalizes the wrapping width before it stores the layout.
        job.wrap.max_width = job.wrap.max_width.round();
        let ppp = ctx.pixels_per_point();
        let key = text_job_hash(&job, ppp.to_bits());
        if let Some(galley) = self
            .galleys
            .get(key)
            .filter(|g| *g.job == job && g.pixels_per_point == ppp)
        {
            return Some(galley.clone());
        }
        let start = self.can_start_work().then(Instant::now)?;
        let cache = job.text.len() <= 256;
        let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
        self.finish_work(start);
        if cache {
            self.galleys.insert(key, galley.clone());
        }
        Some(galley)
    }

    /// A layout that is never deferred: AutomaticSize and other
    /// script-visible geometry (AbsoluteSize, TextBounds) can't wait for a
    /// later frame, or a ProximityPrompt's AutomaticSize X labels stay 0 wide.
    fn layout_now(&mut self, ctx: &egui::Context, job: LayoutJob) -> Arc<egui::Galley> {
        let budgeted = std::mem::replace(&mut self.budgeted, false);
        let galley = self.layout(ctx, job);
        self.budgeted = budgeted;
        galley.expect("an unbudgeted layout always runs")
    }

    pub(super) fn clear_galleys(&mut self) {
        self.galleys = Default::default();
        self.drawn.clear();
    }

    /// `galley` as `r`'s text this frame, or (None: deferred) the text it
    /// last drew, so a label being resized never goes blank.
    fn drawn(&mut self, ctx: &egui::Context, r: Ref, galley: Option<Arc<egui::Galley>>) -> Option<Arc<egui::Galley>> {
        match galley {
            Some(galley) => {
                self.drawn.insert(r, galley.clone());
                Some(galley)
            }
            None => {
                let ppp = ctx.pixels_per_point();
                self.drawn.get(&r).filter(|g| g.pixels_per_point == ppp).cloned()
            }
        }
    }

    /// Forgets the last drawn text of objects that are gone.
    pub(super) fn retain_drawn(&mut self, mut keep: impl FnMut(Ref) -> bool) {
        self.drawn.retain(|r, _| keep(*r));
    }

    fn size(
        &mut self,
        ctx: &egui::Context,
        bounds: egui::Vec2,
        max: f32,
        simple: bool,
        line_height: f32,
        has_custom_size: bool,
        build: impl Fn(f32, bool) -> LayoutJob,
    ) -> Option<f32> {
        let _p = rustudio_core::bench::scope("gui_text_fit");
        let style = build(1.0, !simple);
        let key = text_job_hash(&style, (bounds.x.to_bits(), bounds.y.to_bits(), max.to_bits()));
        let (mut lo, mut hi, mut step) = match self.sizes.get(key).filter(|(job, _)| *job == style) {
            Some((_, FitSearch::Ready(size))) => return Some(*size),
            Some((_, FitSearch::Pending { lo, hi, step })) => (*lo, *hi, *step),
            None => (1.0, max.floor().max(1.0) + 1.0, 0),
        };
        if !self.can_start_work() {
            return None;
        }

        let style_key = text_job_hash(&style, ());
        let mut probes = if simple {
            self.unwrapped.remove(&style_key).filter(|entry| entry.style == style)
                .map(|entry| entry.sizes).unwrap_or_default()
        } else {
            Default::default()
        };
        // Roblox LineHeight scales the gap between lines only, not the single
        // or final line (`text_rows_height`). Reject sizes that cannot fit even
        // one row, allowing for physical-pixel rounding.
        let use_rows_height = !has_custom_size || (line_height - 1.0).abs() >= 1e-4;
        let measured_height = |galley: &egui::Galley, mid: f32| -> f32 {
            if use_rows_height {
                text_rows_height(galley.rows.len(), mid, line_height)
            } else {
                galley.size().y
            }
        };
        let reject_single = simple && !style.text.is_empty();
        let height_limit = bounds.y + 0.5 + ctx.pixels_per_point().recip();
        // Resume this search at the first unmeasured size next frame.
        // A probe is the smallest unit of atlas work.
        let mut search = || {
            while step < 10 && lo + 1.0 < hi {
                let mid = ((lo + hi) * 0.5).floor();
                if reject_single && mid > height_limit {
                    hi = mid;
                    step += 1;
                    continue;
                }
                let measured = if simple {
                    let (single, advance) = match probes.entry(mid.to_bits()) {
                        std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let probe = self.probe(ctx, build(mid, false))?;
                            let sz = egui::vec2(probe.size().x, measured_height(&probe, mid));
                            *entry.insert((sz, probe.intrinsic_size().x))
                        }
                    };
                    // epaint skips the wrapping loop when the paragraph advance
                    // fits the rounded wrap width. No wrap fits a shorter height
                    // than the single row for this uniform text.
                    (advance <= bounds.x.max(1.0).round() || single.y > bounds.y + 0.5).then_some((single, false))
                } else {
                    None
                };
                let (measured, mid_break) = if let Some(measured) = measured {
                    measured
                } else {
                    let mut job = build(mid, true);
                    job.wrap.max_width = job.wrap.max_width.round();
                    let key = text_job_hash(&job, ());
                    if let Some((_, measure, broken)) = self.wrapped.get(key).filter(|(cached, _, _)| *cached == job) {
                        (*measure, *broken)
                    } else {
                        let _p = rustudio_core::bench::scope("gui_text_fit_wrapped");
                        let galley = self.probe(ctx, job)?;
                        let measure = egui::vec2(galley.size().x, measured_height(&galley, mid));
                        let broken = has_mid_word_break(&galley);
                        self.wrapped.insert(key, ((*galley.job).clone(), measure, broken));
                        (measure, broken)
                    }
                };
                if !mid_break && measured.x <= bounds.x + 0.5 && measured.y <= bounds.y + 0.5 {
                    lo = mid;
                } else {
                    hi = mid;
                }
                step += 1;
            }
            Some(lo.clamp(1.0, max.max(1.0)))
        };
        let size = search();
        if simple {
            if self.unwrapped.len() >= 256 || probes.len() >= 1024 {
                self.unwrapped.clear();
            } else {
                self.unwrapped.insert(style_key, UnwrappedProbes { style: style.clone(), sizes: probes });
            }
        }
        self.sizes.insert(key, (style, size.map_or(FitSearch::Pending { lo, hi, step }, FitSearch::Ready)));
        size
    }
}

/// `rect` inside the UIPadding of `r` (a GuiObject or a LayerCollector:
/// Studio pads a ScreenGui's children too, e.g. Laser Tag's 20 px HUD margin).
pub(crate) fn padded(d: &Document, r: Ref, rect: Rect, scale: f32) -> Rect {
    let Some(p) = child_of_class(d, r, "UIPadding") else {
        return rect;
    };
    let l = udim(d, p, "PaddingLeft");
    let rr = udim(d, p, "PaddingRight");
    let t = udim(d, p, "PaddingTop");
    let b = udim(d, p, "PaddingBottom");
    Rect::from_two_pos(
        Pos2::new(
            rect.left() + l[0] * rect.width() + l[1] * scale,
            rect.top() + t[0] * rect.height() + t[1] * scale,
        ),
        Pos2::new(
            rect.right() - rr[0] * rect.width() - rr[1] * scale,
            rect.bottom() - b[0] * rect.height() - b[1] * scale,
        ),
    )
}

/// Roblox multiline text height: `LineHeight` scales the spacing between lines
/// only, not the final line's height (`(rows - 1) * size * line_height + size`).
pub(super) fn text_rows_height(rows: usize, size: f32, line_height: f32) -> f32 {
    if rows <= 1 {
        size
    } else {
        (rows - 1) as f32 * size * line_height + size
    }
}

/// Applies `UISizeConstraint` and `UIAspectRatioConstraint` children of a
/// `UIGridLayout` to its computed cell size `(cw, ch)`.
fn apply_cell_constraints(
    d: &Document,
    lay: Ref,
    mut cw: f32,
    mut ch: f32,
    scale: f32,
    container: egui::Vec2,
) -> (f32, f32) {
    if let Some(c) = child_of_class(d, lay, "UISizeConstraint") {
        let min = vec2(d, c, "MinSize", [0.0, 0.0]);
        let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
        if min[0] <= max[0] && min[1] <= max[1] {
            cw = cw.clamp(constraint_bound(min[0], scale), constraint_bound(max[0], scale));
            ch = ch.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
        }
    }
    if let Some(c) = child_of_class(d, lay, "UIAspectRatioConstraint") {
        let ratio = num(d, c, "AspectRatio", 1.0).max(1e-3);
        if enum_u32(eff_prop(d, c, "AspectType")) == Some(1) {
            if enum_u32(eff_prop(d, c, "DominantAxis")) == Some(1) {
                cw = ch * ratio;
            } else {
                ch = cw / ratio;
            }
            if container.x > 0.0 && cw > container.x {
                cw = container.x;
                ch = cw / ratio;
            }
            if container.y > 0.0 && ch > container.y {
                ch = container.y;
                cw = ch * ratio;
            }
        } else if cw / ch.max(1e-3) > ratio {
            cw = ch * ratio;
        } else {
            ch = cw / ratio;
        }
    }
    (cw, ch)
}

/// Sort children of a `UIGridStyleLayout` according to `SortOrder` (0 Name, 1 Custom, 2 LayoutOrder).
fn sort_layout_order(d: &Document, lay: Ref, sort_order: u32, order: &mut Vec<Ref>) {
    match sort_order {
        0 => order.sort_by_key(|k| name_of(d, *k)),
        1 => {
            if let Some(custom) = super::share().custom_sorts.get(&lay) {
                let rank: HashMap<Ref, usize> = custom
                    .iter()
                    .enumerate()
                    .map(|(i, &r)| (r, i))
                    .collect();
                let fallback = custom.len();
                order.sort_by_key(|k| rank.get(k).copied().unwrap_or(fallback));
            }
        }
        2 => order.sort_by_key(|k| num(d, *k, "LayoutOrder", 0.0) as i64),
        _ => {}
    }
}

/// Compute `(span_x, span_y)` in grid cells for a `UIGridLayout` child that has
/// its own `UISizeConstraint` or `UIAspectRatioConstraint`.
#[allow(clippy::too_many_arguments)]
fn grid_item_span(
    d: &Document,
    k: Ref,
    cw: f32,
    ch: f32,
    px: f32,
    py: f32,
    scale: f32,
    per_line: usize,
    vertical: bool,
) -> (usize, usize) {
    let k_scale = scale * child_of_class(d, k, "UIScale").map_or(1.0, |s| num(d, s, "Scale", 1.0));
    let mut want_w = cw;
    let mut want_h = ch;
    if let Some(sc) = child_of_class(d, k, "UISizeConstraint") {
        let min = vec2(d, sc, "MinSize", [0.0, 0.0]);
        let max = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
        if min[0] <= max[0] && min[1] <= max[1] {
            let mn_x = constraint_bound(min[0], k_scale);
            let mn_y = constraint_bound(min[1], k_scale);
            if mn_x > want_w {
                want_w = mn_x;
            }
            if mn_y > want_h {
                want_h = mn_y;
            }
        }
    }
    let mut sx = if want_w > cw + 1e-3 {
        (((want_w + px) / (cw + px).max(1e-3)) - 1e-3).ceil().max(1.0) as usize
    } else {
        1
    };
    let mut sy = if want_h > ch + 1e-3 {
        (((want_h + py) / (ch + py).max(1e-3)) - 1e-3).ceil().max(1.0) as usize
    } else {
        1
    };
    if let Some(ar) = child_of_class(d, k, "UIAspectRatioConstraint") {
        let ratio = num(d, ar, "AspectRatio", 1.0).max(1e-3);
        let cur_w = sx as f32 * cw + sx.saturating_sub(1) as f32 * px;
        let cur_h = sy as f32 * ch + sy.saturating_sub(1) as f32 * py;
        if enum_u32(eff_prop(d, ar, "AspectType")) == Some(1) {
            if enum_u32(eff_prop(d, ar, "DominantAxis")) == Some(1) {
                let target_w = cur_h * ratio;
                if target_w > cur_w + 1e-3 {
                    sx = (((target_w + px) / (cw + px).max(1e-3)) - 1e-3).ceil().max(1.0) as usize;
                }
            } else {
                let target_h = cur_w / ratio;
                if target_h > cur_h + 1e-3 {
                    sy = (((target_h + py) / (ch + py).max(1e-3)) - 1e-3).ceil().max(1.0) as usize;
                }
            }
        }
    }
    let cap = per_line.max(1);
    if vertical {
        sy = sy.min(cap);
    } else {
        sx = sx.min(cap);
    }
    (sx.max(1), sy.max(1))
}

/// Pack grid items with per-item `(span_x, span_y)` into a 2D occupancy grid.
/// Returns `(placements: Vec<(col, row, span_x, span_y)>, total_cols, total_rows)`.
fn pack_grid_spans(
    spans: &[(usize, usize)],
    per_line: usize,
    vertical: bool,
) -> (Vec<(usize, usize, usize, usize)>, usize, usize) {
    let n = spans.len();
    if n == 0 {
        return (Vec::new(), 0, 0);
    }
    let per_line = per_line.max(1);
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let mut out = Vec::with_capacity(n);
    let mut max_c = 0usize;
    let mut max_r = 0usize;
    for &(sx, sy) in spans {
        let (s_main, s_cross) = if vertical { (sy, sx) } else { (sx, sy) };
        let s_main = s_main.min(per_line).max(1);
        let s_cross = s_cross.max(1);
        let mut line = 0usize;
        let (line, slot) = 'search: loop {
            while occ.len() < line + s_cross {
                occ.push(vec![false; per_line]);
            }
            for slot in 0..=(per_line - s_main) {
                let mut free = true;
                'chk: for dl in 0..s_cross {
                    for ds in 0..s_main {
                        if occ[line + dl][slot + ds] {
                            free = false;
                            break 'chk;
                        }
                    }
                }
                if free {
                    for dl in 0..s_cross {
                        for ds in 0..s_main {
                            occ[line + dl][slot + ds] = true;
                        }
                    }
                    break 'search (line, slot);
                }
            }
            line += 1;
        };
        let (c, r) = if vertical { (line, slot) } else { (slot, line) };
        max_c = max_c.max(c + sx);
        max_r = max_r.max(r + sy);
        out.push((c, r, sx, sy));
    }
    (out, max_c, max_r)
}

/// Constrained flex distribution for `UITableLayout` tracks (`FillEmptySpaceRows` /
/// `FillEmptySpaceColumns`), growing or shrinking tracks to `avail` while respecting
/// per-track `[min, max]` bounds.
fn layout_table_tracks(sizes: &mut [f32], mins: &[f32], maxs: &[f32], avail: f32) {
    let n = sizes.len();
    if n == 0 || !avail.is_finite() {
        return;
    }
    let base: Vec<f32> = sizes.to_vec();
    for i in 0..n {
        if mins[i] <= maxs[i] {
            sizes[i] = sizes[i].clamp(mins[i], maxs[i]);
        }
    }
    let sum: f32 = sizes.iter().sum();
    if sum < avail - 1e-4 {
        let mut frozen = vec![false; n];
        for _ in 0..n {
            let cur: f32 = sizes.iter().sum();
            let rem = avail - cur;
            if rem <= 1e-4 {
                break;
            }
            let wsum: f32 = (0..n)
                .filter(|&i| !frozen[i])
                .map(|i| base[i].max(1e-3))
                .sum();
            if wsum <= 0.0 {
                break;
            }
            let mut clamped = false;
            for i in 0..n {
                if frozen[i] {
                    continue;
                }
                let want = sizes[i] + rem * base[i].max(1e-3) / wsum;
                if want > maxs[i] {
                    sizes[i] = maxs[i];
                    frozen[i] = true;
                    clamped = true;
                }
            }
            if !clamped {
                for i in 0..n {
                    if !frozen[i] {
                        sizes[i] += rem * base[i].max(1e-3) / wsum;
                    }
                }
                break;
            }
        }
    } else if sum > avail + 1e-4 {
        let mut frozen = vec![false; n];
        for _ in 0..n {
            let cur: f32 = sizes.iter().sum();
            let over = cur - avail;
            if over <= 1e-4 {
                break;
            }
            let wsum: f32 = (0..n)
                .filter(|&i| !frozen[i] && sizes[i] > mins[i] + 1e-4)
                .map(|i| sizes[i].max(1e-3))
                .sum();
            if wsum <= 0.0 {
                break;
            }
            let mut clamped = false;
            for i in 0..n {
                if frozen[i] || sizes[i] <= mins[i] + 1e-4 {
                    continue;
                }
                let want = sizes[i] - over * sizes[i].max(1e-3) / wsum;
                if want < mins[i] {
                    sizes[i] = mins[i];
                    frozen[i] = true;
                    clamped = true;
                }
            }
            if !clamped {
                for i in 0..n {
                    if !frozen[i] && sizes[i] > mins[i] + 1e-4 {
                        sizes[i] -= over * sizes[i].max(1e-3) / wsum;
                    }
                }
                break;
            }
        }
    }
}

/// Signed slot offset of page `i` relative to `cur` in a `Circular` `UIPageLayout`
/// of `n` pages. Moving forward (`dir > 0`) keeps `n/2` positive (`0,1,2,-1` for
/// `n=4`); initial or backward (`dir <= 0`) wraps `(n+1)/2` negative (`0,1,-2,-1`).
fn wrap_page_slot(i: usize, cur: usize, n: usize, dir: i8) -> i32 {
    if n == 0 {
        return 0;
    }
    let d = ((i as i32 - cur as i32).rem_euclid(n as i32)) as usize;
    let wrap_neg = if dir > 0 {
        d > n / 2
    } else {
        d >= (n + 1) / 2
    };
    if wrap_neg {
        d as i32 - n as i32
    } else {
        d as i32
    }
}

/// 2D affine map (turns of rotated GuiObjects).
#[derive(Clone, Copy, Debug)]
pub(super) struct Aff {
    m: [f32; 4],
    t: [f32; 2],
}

impl Aff {
    pub(super) const ID: Aff = Aff {
        m: [1.0, 0.0, 0.0, 1.0],
        t: [0.0, 0.0],
    };
    pub(super) fn apply(&self, p: Pos2) -> Pos2 {
        Pos2::new(
            self.m[0] * p.x + self.m[1] * p.y + self.t[0],
            self.m[2] * p.x + self.m[3] * p.y + self.t[1],
        )
    }
    /// `self` first, then `o`.
    pub(super) fn then(&self, o: &Aff) -> Aff {
        let m = [
            o.m[0] * self.m[0] + o.m[1] * self.m[2],
            o.m[0] * self.m[1] + o.m[1] * self.m[3],
            o.m[2] * self.m[0] + o.m[3] * self.m[2],
            o.m[2] * self.m[1] + o.m[3] * self.m[3],
        ];
        let t = o.apply(Pos2::new(self.t[0], self.t[1]));
        Aff { m, t: [t.x, t.y] }
    }
    pub(super) fn translate(delta: egui::Vec2) -> Aff {
        Aff { m: [1.0, 0.0, 0.0, 1.0], t: [delta.x, delta.y] }
    }
    pub(super) fn scale(sx: f32, sy: f32) -> Aff {
        Aff { m: [sx, 0.0, 0.0, sy], t: [0.0, 0.0] }
    }
    fn rotate_about(c: Pos2, deg: f32) -> Aff {
        let (s, co) = deg.to_radians().sin_cos();
        Aff {
            m: [co, -s, s, co],
            t: [c.x - co * c.x + s * c.y, c.y - s * c.x - co * c.y],
        }
    }
    pub(super) fn same(&self, o: &Aff) -> bool {
        self.m == o.m && self.t == o.t
    }
    pub(super) fn is_id(&self) -> bool {
        self.m == [1.0, 0.0, 0.0, 1.0] && self.t == [0.0, 0.0]
    }
    pub(super) fn inverse(&self) -> Option<Aff> {
        let det = self.m[0] * self.m[3] - self.m[1] * self.m[2];
        if det.abs() < 1e-6 {
            return None;
        }
        let inv = 1.0 / det;
        let m = [self.m[3] * inv, -self.m[1] * inv, -self.m[2] * inv, self.m[0] * inv];
        let tx = -(m[0] * self.t[0] + m[1] * self.t[1]);
        let ty = -(m[2] * self.t[0] + m[3] * self.t[1]);
        Some(Aff { m, t: [tx, ty] })
    }
}

/// One shape in canvas space with its clip, turn and draw order.
#[derive(Clone)]
pub(super) struct Item {
    pub shape: Shape,
    pub clip: Rect,
    /// Canvas-space half-planes `[nx, ny, d]` (`nx*x + ny*y + d >= 0` inside)
    /// from rotated `ClipsDescendants` / `CanvasGroup` ancestors, if any.
    pub rot_clips: Option<Arc<[[f32; 3]]>>,
    pub aff: Aff,
    pub z: i32,
    pub seq: usize,
    /// The object that drew it.
    pub by: Ref,
    /// Its canvas bounds and triangles (turned, clipped) once tessellated;
    /// shared with the memo it is replayed from, so a kept item is
    /// tessellated once (None: draws nothing).
    pub tess: Arc<std::sync::OnceLock<Option<(Rect, Arc<Mesh>)>>>,
}

/// A clickable / hoverable object found while drawing (canvas space).
#[derive(Clone)]
pub(super) struct LocalHit {
    pub r: Ref,
    pub rect: Rect,
    pub aff: Aff,
    pub clip: Option<Rect>,
    pub corner: [f32; 4],
    pub button: bool,
    pub textbox: bool,
    pub sink: bool,
    pub scrolling: bool,
    pub scroll_left: bool,
    pub scroll_thickness: f32,
    pub page_layout: Option<(Ref, bool, bool, bool)>,
    /// Draggable (with Active), or holds an enabled UIDragDetector.
    pub drag: bool,
    /// Drew something of its own (background, image, text, stroke…); an
    /// empty transparent container isn't picked by edit-mode clicks.
    pub painted: bool,
    /// Its ZIndex under a Global ZIndexBehavior root (0 otherwise): a
    /// Global root's hits are ordered by it as its drawing is.
    pub z: i32,
}

/// A drawn GuiObject's output from its last walk, in order: runs of its own
/// pieces (shapes, hit boxes, layout boxes, what it read) and its children,
/// each kept in its own `Memo`. Valid while the walk would reach it with the
/// same inputs (`key`) and no journal mark touched it or anything under it
/// (gui_input.rs `memo_up` drops it and every ancestor's, like Studio's
/// LayoutDirty / ViewportDirty bits going up the LayoutNode tree).
pub(super) struct Memo {
    key: [u32; 28],
    pub(super) segs: Vec<Seg>,
}

pub(super) enum Seg {
    Own {
        items: Vec<Item>,
        hits: Vec<LocalHit>,
        boxes: Vec<(Ref, GuiBox)>,
        reads: Vec<(Ref, Ref)>,
        kids: Vec<Ref>,
        vfs: Vec<(Ref, [u32; 2], egui::TextureId)>,
    },
    Child { r: Ref, parent: Rect, laid: Option<Rect>, dn: Down },
}

/// A memo being written: where its current run of own pieces starts.
pub(super) struct Rec {
    start: [usize; 6],
    segs: Vec<Seg>,
    no_cache: Option<&'static str>,
}

/// Laying out one GUI root.
pub(super) struct Walk<'a, 'b> {
    pub gui: &'a mut Gui,
    pub ctx: &'a egui::Context,
    pub input: &'a mut DrawIn<'b>,
    pub items: Vec<Item>,
    pub hits: Vec<LocalHit>,
    pub seq: usize,
    /// Every layout written, to keep for frames this GUI isn't walked.
    pub boxes: Vec<(Ref, GuiBox)>,
    pub global_z: bool,
    /// Added to canvas positions for AbsolutePosition (ScreenGui inset).
    pub abs_offset: [f32; 2],
    /// A ScreenGui's canvas origin on screen (UIBlur samples the view there).
    pub screen: Option<Pos2>,
    /// SafeAreaCompatibility.FullscreenExtension: (safe_area, full_screen) in
    /// canvas coordinates when a simulated device has notch/home-bar insets.
    pub fullscreen_ext: Option<(Rect, Rect)>,
    /// The object being walked (none at the root): who reads what.
    pub cur: Ref,
    /// Memos being written, innermost last; and replay depth.
    pub rec: Vec<Rec>,
    pub replaying: u32,
    /// Pre-computed cell rects from a parent `UITableLayout`, consumed when
    /// walking each row/column strip's direct children.
    pub table_cells: HashMap<Ref, Rect>,
}

/// Inherited while walking down the tree.
#[derive(Clone, Copy)]
pub(super) struct Down {
    pub aff: Aff,
    pub clip: Rect,
    pub alpha: f32,
    pub tint: [f32; 3],
    /// UIScale so far (offsets, text sizes and strokes grow with it).
    pub scale: f32,
    pub z: i32,
    /// The ancestors' Rotation summed (AbsoluteRotation adds its own).
    pub turn: f32,
}

impl Walk<'_, '_> {
    /// rustudio extension (not Studio): Roblox's chat input bar only takes
    /// clicks on its one-line TextBox, a thin strip inside the pill's
    /// padding. A press anywhere on the pill (ExperienceChat's InputGroup)
    /// focuses that TextBox here. The send button is drawn later, so its own
    /// hit stays on top.
    fn chat_pill_hit(&mut self, d: &Document, tb: Ref) {
        let parent = |r: Ref| d.dom.get_by_ref(r).map(|i| i.parent()).filter(|p| p.is_some());
        let named = |r: Ref, n: &str| name_of(d, r) == n;
        let group = parent(tb)
            .filter(|r| named(*r, "InputGroup"))
            .or_else(|| {
                let tbc = parent(tb).filter(|r| named(*r, "TextBoxContainer"))?;
                let tc = parent(tbc).filter(|r| named(*r, "TextContainer"))?;
                parent(tc).filter(|r| named(*r, "InputGroup"))
            });
        let Some(group) = group else { return };
        let mut a = Some(group);
        let mut in_chat = false;
        while let Some(r) = a {
            if named(r, "ExperienceChat") {
                in_chat = true;
                break;
            }
            a = parent(r);
        }
        if !in_chat {
            return;
        }
        let Some(pill) = self.hits.iter().rev().find(|h| h.r == group).cloned() else { return };
        self.hits.push(LocalHit { r: tb, button: false, textbox: true, sink: true, drag: false, painted: false, ..pill });
    }

    fn push(&mut self, shape: Shape, dn: &Down) {
        self.seq += 1;
        self.items.push(Item {
            shape,
            clip: dn.clip,
            rot_clips: self.gui.rot_clips_arc.clone(),
            aff: dn.aff,
            z: dn.z,
            seq: self.seq,
            by: self.cur,
            tess: Default::default(),
        });
    }

    /// Lays out and draws the GuiObject children of `parent` inside `content`.
    pub(super) fn children(&mut self, parent: Ref, content: Rect, dn: Down) {
        let d = self.input.doc;
        // Folders organize GUI descendants without introducing a layout box.
        // Skip script/data-only Folders (e.g. CoreGui.RobloxGui.Modules with
        // 2,250+ ModuleScripts) using a per-tree_revision memo; `cache_marks`
        // walks Folder ancestors on Mark::Tree so inserting a GuiObject into a
        // previously skipped Folder still invalidates this root.
        fn folder_has_gui(d: &Document, folder: Ref, cache: &mut rustc_hash::FxHashMap<Ref, bool>) -> bool {
            if let Some(&v) = cache.get(&folder) {
                return v;
            }
            let mut has = false;
            if let Some(inst) = d.dom.get_by_ref(folder) {
                for &child in inst.children() {
                    match d.class_of(child).as_deref() {
                        Some("Folder") => {
                            if folder_has_gui(d, child, cache) {
                                has = true;
                                break;
                            }
                        }
                        Some(class) if doc::is_a(class, "GuiObject") => {
                            has = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            cache.insert(folder, has);
            has
        }
        fn gui_children(d: &Document, parent: Ref, out: &mut Vec<Ref>, gui: &mut Gui, by: Ref) {
            gui.walk_kids.push(parent);
            let Some(inst) = d.dom.get_by_ref(parent) else { return };
            for &child in inst.children() {
                match d.class_of(child).as_deref() {
                    Some("Folder") => {
                        gui.walk_reads.push((child, by));
                        if folder_has_gui(d, child, &mut gui.folder_has_gui) {
                            gui_children(d, child, out, gui, by);
                        } else {
                            gui.walk_kids.push(child);
                        }
                    }
                    Some(class) if doc::is_a(class, "GuiObject") => {
                        gui.walk_reads.push((child, by));
                        out.push(child);
                    }
                    Some(class) if by.is_none() && (matches!(class, "Path2D" | "ParticleEmitter2D") || doc::is_a(class, "UIBase")) => {
                        gui.walk_reads.push((child, by));
                    }
                    _ => {}
                }
            }
        }
        let rev = (d.id, d.tree_revision);
        if self.gui.folder_has_gui_rev != rev {
            self.gui.folder_has_gui.clear();
            self.gui.folder_has_gui_rev = rev;
        }
        let mut kids = Vec::new();
        gui_children(d, parent, &mut kids, self.gui, self.cur);
        let placed = self.place_children(parent, content, dn.scale, false);
        // Under ZIndexBehavior.Sibling, siblings draw and hit-test in ZIndex
        // order (ties by child order). Under ZIndexBehavior.Global, items and
        // hits are stably sorted by ZIndex across the entire root after walking,
        // so walking children in DOM order preserves equal-ZIndex tree order
        // (preventing a lower-ZIndex container's higher-ZIndex child buttons
        // from being pushed behind an earlier sibling with the same ZIndex).
        let mut sorted = kids;
        if !self.global_z {
            sorted.sort_by_key(|k| num(d, *k, "ZIndex", 1.0) as i32);
        }
        for k in sorted {
            self.object_memo(k, content, placed.get(&k).copied(), dn);
        }
        // Path2D children of GuiBase2d containers (drawn over siblings in ZIndex order).
        self.paths2d(parent, content, &dn);
    }

    /// Computes layout slots and their content extent without visiting or painting the slots.
    pub(super) fn place_children(&mut self, parent: Ref, content: Rect, scale: f32, reading: bool) -> HashMap<Ref, Rect> {
        let d = self.input.doc;
        // UIGridStyleLayouts lay out only direct visible GuiObject children of
        // `parent` (not GuiObjects nested inside a Folder child, though those
        // are still rendered via `kids`).
        let direct_kids: Vec<Ref> = children(d, parent)
            .into_iter()
            .filter(|k| {
                d.class_of(*k).is_some_and(|c| doc::is_a(&c, "GuiObject"))
                    && boolp(d, *k, "Visible", true)
            })
            .collect();
        let list_layout = child_of_class(d, parent, "UIListLayout");
        let page_layout = child_of_class(d, parent, "UIPageLayout");
        let grid_layout = child_of_class(d, parent, "UIGridLayout");
        let table_layout = child_of_class(d, parent, "UITableLayout");
        let mut placed: HashMap<Ref, Rect> = HashMap::new();
        let mut from_table = false;
        if !self.table_cells.is_empty() {
            for k in &direct_kids {
                if let Some(rc) = self.table_cells.remove(k) {
                    placed.insert(*k, rc);
                    from_table = true;
                }
            }
        }
        if !from_table {
        if let Some(lay) = grid_layout.or(table_layout).or(page_layout).or(list_layout) {
            let mut order: Vec<Ref> = direct_kids;
            // SortOrder: Name 0, Custom 1, LayoutOrder 2.
            let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
            sort_layout_order(d, lay, sort_order, &mut order);
            let halign = enum_u32(eff_prop(d, lay, "HorizontalAlignment")).unwrap_or(1); // Center 0, Left 1, Right 2
            let valign = enum_u32(eff_prop(d, lay, "VerticalAlignment")).unwrap_or(1); // Center 0, Top 1, Bottom 2
            let default_dir = if Some(lay) == page_layout { 0 } else { 1 };
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(default_dir) == 1;
            if Some(lay) == grid_layout {
                let cell = udim2(d, lay, "CellSize");
                let pad = udim2(d, lay, "CellPadding");
                let (cw, ch) = apply_cell_constraints(
                    d,
                    lay,
                    cell[0] * content.width() + cell[1] * scale,
                    cell[2] * content.height() + cell[3] * scale,
                    scale,
                    content.size(),
                );
                let px = pad[0] * content.width() + pad[1] * scale;
                let py = pad[2] * content.height() + pad[3] * scale;
                let max_cells = num(d, lay, "FillDirectionMaxCells", 0.0) as usize;
                let start_corner = enum_u32(eff_prop(d, lay, "StartCorner")).unwrap_or(0); // TL 0, TR 1, BL 2, BR 3
                let fit = if vertical {
                    ((content.height() + py) / (ch + py).max(1e-3) + 0.001).floor()
                } else {
                    ((content.width() + px) / (cw + px).max(1e-3) + 0.001).floor()
                };
                let mut per_line = (fit as usize).max(1);
                if max_cells > 0 {
                    per_line = per_line.min(max_cells);
                }
                let n = order.len();
                let spans: Vec<(usize, usize)> = order
                    .iter()
                    .map(|&k| {
                        self.gui.walk_kids.push(k);
                        grid_item_span(d, k, cw, ch, px, py, scale, per_line, vertical)
                    })
                    .collect();
                let any_multi = spans.iter().any(|&(sx, sy)| sx > 1 || sy > 1);
                let (placements, cols, rows) = if any_multi {
                    pack_grid_spans(&spans, per_line, vertical)
                } else {
                    let lines = n.div_ceil(per_line).max(1);
                    let (cols, rows) = if vertical {
                        (lines, per_line.min(n.max(1)))
                    } else {
                        (per_line.min(n.max(1)), lines)
                    };
                    let ps: Vec<(usize, usize, usize, usize)> = (0..n)
                        .map(|i| {
                            let (c, r) = if vertical {
                                (i / per_line, i % per_line)
                            } else {
                                (i % per_line, i / per_line)
                            };
                            (c, r, 1, 1)
                        })
                        .collect();
                    (ps, cols, rows)
                };
                let total_w = cols as f32 * cw + cols.saturating_sub(1) as f32 * px;
                let total_h = rows as f32 * ch + rows.saturating_sub(1) as f32 * py;
                let x0 = content.left()
                    + match halign {
                        0 => (content.width() - total_w) * 0.5,
                        2 => content.width() - total_w,
                        _ => 0.0,
                    };
                let y0 = content.top()
                    + match valign {
                        0 => (content.height() - total_h) * 0.5,
                        2 => content.height() - total_h,
                        _ => 0.0,
                    };
                let flip_x = matches!(start_corner, 1 | 3);
                let flip_y = matches!(start_corner, 2 | 3);
                for (i, k) in order.iter().enumerate() {
                    let (mut c, mut r, sx, sy) = placements[i];
                    if flip_x {
                        c = cols.saturating_sub(c + sx);
                    }
                    if flip_y {
                        r = rows.saturating_sub(r + sy);
                    }
                    let w = sx as f32 * cw + sx.saturating_sub(1) as f32 * px;
                    let h = sy as f32 * ch + sy.saturating_sub(1) as f32 * py;
                    placed.insert(
                        *k,
                        Rect::from_min_size(
                            Pos2::new(x0 + c as f32 * (cw + px), y0 + r as f32 * (ch + py)),
                            egui::vec2(w, h),
                        ),
                    );
                }
                let lay_box = GuiBox {
                    size: if n > 0 { [total_w, total_h] } else { [0.0, 0.0] },
                    canvas: Some(if n > 0 { [cols as f32, rows as f32] } else { [0.0, 0.0] }),
                    window: Some([cw / scale.max(1e-6), ch / scale.max(1e-6)]),
                    ..Default::default()
                };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else if Some(lay) == table_layout {
                // MajorAxis: RowMajor 0, ColumnMajor 1; XOR with FillDirection (Vertical 1 vs Horizontal 0).
                let major_col = (enum_u32(eff_prop(d, lay, "MajorAxis")).unwrap_or(0) == 1) ^ !vertical;
                let fill_cols = boolp(d, lay, "FillEmptySpaceColumns", false);
                let fill_rows = boolp(d, lay, "FillEmptySpaceRows", false);
                let pad = udim2(d, lay, "Padding");
                let pad_x = pad[0] * content.width() + pad[1] * scale;
                let pad_y = pad[2] * content.height() + pad[3] * scale;
                let read_sc = |node: Ref| -> ([f32; 2], [f32; 2]) {
                    let k_scale = scale * child_of_class(d, node, "UIScale").map_or(1.0, |s| num(d, s, "Scale", 1.0));
                    if let Some(sc) = child_of_class(d, node, "UISizeConstraint") {
                        let mn = vec2(d, sc, "MinSize", [0.0, 0.0]);
                        let mx = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                        if mn[0] <= mx[0] && mn[1] <= mx[1] {
                            return (
                                [constraint_bound(mn[0], k_scale).max(0.0), constraint_bound(mn[1], k_scale).max(0.0)],
                                [constraint_bound(mx[0], k_scale), constraint_bound(mx[1], k_scale)],
                            );
                        }
                    }
                    ([0.0, 0.0], [f32::INFINITY, f32::INFINITY])
                };
                let mut strip_cells: Vec<(Ref, Vec<(Ref, egui::Vec2)>)> = Vec::with_capacity(order.len());
                let mut max_minor = 0usize;
                for &strip in &order {
                    self.gui.walk_kids.push(strip);
                    let mut cells: Vec<Ref> = children(d, strip)
                        .into_iter()
                        .filter(|c| {
                            d.class_of(*c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                                && boolp(d, *c, "Visible", true)
                        })
                        .collect();
                    sort_layout_order(d, lay, sort_order, &mut cells);
                    let measured: Vec<(Ref, egui::Vec2)> = cells
                        .into_iter()
                        .map(|c| {
                            self.gui.walk_reads.push((c, self.cur));
                            (c, self.own_size(c, content, scale, 0))
                        })
                        .collect();
                    max_minor = max_minor.max(measured.len());
                    strip_cells.push((strip, measured));
                }
                let n_strips = strip_cells.len();
                let (n_cols, n_rows) = if major_col { (n_strips, max_minor) } else { (max_minor, n_strips) };
                let mut col_w = vec![0.0f32; n_cols];
                let mut col_min = vec![0.0f32; n_cols];
                let mut col_max = vec![f32::INFINITY; n_cols];
                let mut row_h = vec![0.0f32; n_rows];
                let mut row_min = vec![0.0f32; n_rows];
                let mut row_max = vec![f32::INFINITY; n_rows];
                for (si, (strip, cells)) in strip_cells.iter().enumerate() {
                    let (smn, smx) = read_sc(*strip);
                    if major_col {
                        col_min[si] = col_min[si].max(smn[0]);
                        col_max[si] = col_max[si].min(smx[0]);
                    } else {
                        row_min[si] = row_min[si].max(smn[1]);
                        row_max[si] = row_max[si].min(smx[1]);
                    }
                    for (ci, (cell, sz)) in cells.iter().enumerate() {
                        let (c_idx, r_idx) = if major_col { (si, ci) } else { (ci, si) };
                        col_w[c_idx] = col_w[c_idx].max(sz.x);
                        row_h[r_idx] = row_h[r_idx].max(sz.y);
                        let (cmn, cmx) = read_sc(*cell);
                        col_min[c_idx] = col_min[c_idx].max(cmn[0]);
                        col_max[c_idx] = col_max[c_idx].min(cmx[0]);
                        row_min[r_idx] = row_min[r_idx].max(cmn[1]);
                        row_max[r_idx] = row_max[r_idx].min(cmx[1]);
                    }
                }
                let fill_x = if major_col { fill_rows } else { fill_cols };
                let fill_y = if major_col { fill_cols } else { fill_rows };
                if fill_x && n_cols > 0 {
                    let avail = (content.width() - pad_x * n_cols.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut col_w, &col_min, &col_max, avail);
                }
                if fill_y && n_rows > 0 {
                    let avail = (content.height() - pad_y * n_rows.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut row_h, &row_min, &row_max, avail);
                }
                // Second pass: cells with UIAspectRatioConstraint constrain opposite track size.
                let mut re_solve_x = false;
                let mut re_solve_y = false;
                for (si, (_, cells)) in strip_cells.iter().enumerate() {
                    for (ci, (cell, _)) in cells.iter().enumerate() {
                        if let Some(ar) = child_of_class(d, *cell, "UIAspectRatioConstraint") {
                            let ratio = num(d, ar, "AspectRatio", 1.0).max(1e-3);
                            let (c_idx, r_idx) = if major_col { (si, ci) } else { (ci, si) };
                            let dom = enum_u32(eff_prop(d, ar, "DominantAxis")).unwrap_or(0);
                            if dom == 1 {
                                let w = row_h[r_idx] * ratio;
                                if w > col_w[c_idx] + 1e-3 {
                                    col_w[c_idx] = w.clamp(col_min[c_idx], col_max[c_idx].max(col_min[c_idx]));
                                    re_solve_x = true;
                                }
                            } else {
                                let h = col_w[c_idx] / ratio;
                                if h > row_h[r_idx] + 1e-3 {
                                    row_h[r_idx] = h.clamp(row_min[r_idx], row_max[r_idx].max(row_min[r_idx]));
                                    re_solve_y = true;
                                }
                            }
                        }
                    }
                }
                if re_solve_x && fill_x && n_cols > 0 {
                    let avail = (content.width() - pad_x * n_cols.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut col_w, &col_min, &col_max, avail);
                }
                if re_solve_y && fill_y && n_rows > 0 {
                    let avail = (content.height() - pad_y * n_rows.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut row_h, &row_min, &row_max, avail);
                }
                let total_w = col_w.iter().sum::<f32>() + pad_x * col_w.len().saturating_sub(1) as f32;
                let total_h = row_h.iter().sum::<f32>() + pad_y * row_h.len().saturating_sub(1) as f32;
                let x0 = content.left()
                    + match halign {
                        0 => (content.width() - total_w) * 0.5,
                        2 => content.width() - total_w,
                        _ => 0.0,
                    };
                let y0 = content.top()
                    + match valign {
                        0 => (content.height() - total_h) * 0.5,
                        2 => content.height() - total_h,
                        _ => 0.0,
                    };
                let mut col_x = Vec::with_capacity(col_w.len());
                let mut cx = x0;
                for &w in &col_w {
                    col_x.push(cx);
                    cx += w + pad_x;
                }
                let mut row_y = Vec::with_capacity(row_h.len());
                let mut ry = y0;
                for &h in &row_h {
                    row_y.push(ry);
                    ry += h + pad_y;
                }
                for (si, (strip, cells)) in strip_cells.iter().enumerate() {
                    let strip_rect = if major_col {
                        Rect::from_min_size(Pos2::new(col_x[si], y0), egui::vec2(col_w[si], total_h))
                    } else {
                        Rect::from_min_size(Pos2::new(x0, row_y[si]), egui::vec2(total_w, row_h[si]))
                    };
                    placed.insert(*strip, strip_rect);
                    if self.replaying == 0 {
                        self.gui.memo.remove(strip);
                    }
                    for (ci, (cell, _)) in cells.iter().enumerate() {
                        let cell_rect = if major_col {
                            Rect::from_min_size(Pos2::new(col_x[si], row_y[ci]), egui::vec2(col_w[si], row_h[ci]))
                        } else {
                            Rect::from_min_size(Pos2::new(col_x[ci], row_y[si]), egui::vec2(col_w[ci], row_h[si]))
                        };
                        self.table_cells.insert(*cell, cell_rect);
                    }
                }
                let lay_box = GuiBox {
                    size: if n_strips > 0 { [total_w, total_h] } else { [0.0, 0.0] },
                    ..Default::default()
                };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else if Some(lay) == page_layout {
                let pad = udim(d, lay, "Padding");
                let gap = pad[0]
                    * if vertical {
                        content.height()
                    } else {
                        content.width()
                    }
                    + pad[1] * scale;
                let circular = boolp(d, lay, "Circular", false);
                let n = order.len();
                let (slot_w, slot_h) = (content.width(), content.height());
                let slot_main = if vertical { slot_h } else { slot_w };
                let stride = slot_main + gap;
                let page_state = super::share().pages.get(&lay).copied();
                let (from_idx, to_idx, alpha, dir) = match page_state {
                    Some((from, to, a, dir)) if n > 0 => {
                        let ti = order.iter().position(|&r| r == to).unwrap_or(0);
                        let fi = order.iter().position(|&r| r == from).unwrap_or(ti);
                        if a < 1.0 && fi != ti {
                            self.gui.no_cache = Some("page sliding");
                        }
                        (fi, ti, a, dir)
                    }
                    _ => (0, 0, 1.0, 0),
                };
                let cur_pos = if from_idx == to_idx || alpha >= 1.0 {
                    to_idx as f32
                } else if circular && n > 0 {
                    let step = if dir > 0 {
                        ((to_idx + n - from_idx) % n) as i32
                    } else if dir < 0 {
                        -(((from_idx + n - to_idx) % n) as i32)
                    } else {
                        wrap_page_slot(to_idx, from_idx, n, 0)
                    };
                    from_idx as f32 + step as f32 * alpha
                } else {
                    from_idx as f32 + (to_idx as f32 - from_idx as f32) * alpha
                };
                for (i, k) in order.iter().enumerate() {
                    let slot_off = if circular && n > 0 {
                        if alpha >= 1.0 || from_idx == to_idx {
                            wrap_page_slot(i, to_idx, n, dir) as f32
                        } else {
                            let mut delta = (i as f32 - cur_pos).rem_euclid(n as f32);
                            if dir > 0 {
                                if delta > (n / 2) as f32 {
                                    delta -= n as f32;
                                }
                            } else if delta >= ((n + 1) / 2) as f32 {
                                delta -= n as f32;
                            }
                            delta
                        }
                    } else {
                        i as f32 - cur_pos
                    };
                    let s = self.layout_item_size(*k, content, scale, reading);
                    let (sx, sy) = if vertical {
                        (content.left(), content.top() + slot_off * stride)
                    } else {
                        (content.left() + slot_off * stride, content.top())
                    };
                    let ax = match halign {
                        0 => (slot_w - s.x) * 0.5,
                        2 => slot_w - s.x,
                        _ => 0.0,
                    };
                    let ay = match valign {
                        0 => (slot_h - s.y) * 0.5,
                        2 => slot_h - s.y,
                        _ => 0.0,
                    };
                    placed.insert(*k, Rect::from_min_size(Pos2::new(sx + ax, sy + ay), s));
                }
                let acs = if n == 0 {
                    [0.0, 0.0]
                } else {
                    let total_main = n as f32 * slot_main + (n - 1) as f32 * gap;
                    if vertical {
                        [slot_w, total_main]
                    } else {
                        [total_main, slot_h]
                    }
                };
                let lay_box = GuiBox { size: acs, ..Default::default() };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else {
                let pad = udim(d, lay, "Padding");
                let gap = pad[0]
                    * if vertical {
                        content.height()
                    } else {
                        content.width()
                    }
                    + pad[1] * scale;
                // The flex settings (list-flex-layouts): Wraps breaks the
                // list into lines at the fill axis' extent; HorizontalFlex /
                // VerticalFlex (UIFlexAlignment: None 0, Fill 1, SpaceAround
                // 2, SpaceBetween 3, SpaceEvenly 4) grow/shrink the items or
                // spread them along the fill axis, and spread the lines across
                // it; ItemLineAlignment (Automatic 0, Start 1, Center 2, End 3,
                // Stretch 4) sets the items within their line.
                let is_list = Some(lay) == list_layout;
                let wraps = is_list && boolp(d, lay, "Wraps", false);
                let hflex = if is_list { enum_u32(eff_prop(d, lay, "HorizontalFlex")).unwrap_or(0) } else { 0 };
                let vflex = if is_list { enum_u32(eff_prop(d, lay, "VerticalFlex")).unwrap_or(0) } else { 0 };
                let (main_flex, cross_flex) = if vertical { (vflex, hflex) } else { (hflex, vflex) };
                // Center 0, Left / Top 1, Right / Bottom 2 on each axis.
                let (main_align, cross_align) = if vertical { (valign, halign) } else { (halign, valign) };
                let line_align = match if is_list { enum_u32(eff_prop(d, lay, "ItemLineAlignment")).unwrap_or(0) } else { 0 } {
                    // Automatic: the alignment across the fill axis — and
                    // Fill across stretches the items to their line.
                    0 if cross_flex == 1 => 4,
                    0 => match cross_align {
                        0 => 2,
                        2 => 3,
                        _ => 1,
                    },
                    a => a,
                };
                let (room_main, room_cross) = if vertical {
                    (content.height(), content.width())
                } else {
                    (content.width(), content.height())
                };
                let mut sizes: Vec<egui::Vec2> = order
                    .iter()
                    .map(|k| self.layout_item_size(*k, content, scale, reading))
                    .collect();
                struct FlexItemMeta {
                    gr: f32,
                    sr: f32,
                    ila: u32,
                    min_main: f32,
                    max_main: f32,
                    min_cross: f32,
                    max_cross: f32,
                    aspect: Option<(f32, u32, u32)>, // (ratio, aspect_type, dominant_axis)
                }
                let flex_items: Vec<FlexItemMeta> = order.iter().map(|k| {
                    self.gui.walk_kids.push(*k);
                    let (gr, sr, ila) = match child_of_class(d, *k, "UIFlexItem") {
                        Some(item) => {
                            self.gui.walk_reads.push((item, self.cur));
                            let (g, s) = flex_ratios(d, item);
                            let a = enum_u32(eff_prop(d, item, "ItemLineAlignment")).unwrap_or(0);
                            (g, s, a)
                        }
                        None => if main_flex == 1 { (1.0, 1.0, 0) } else { (0.0, 0.0, 0) },
                    };
                    let own_scale = child_of_class(d, *k, "UIScale")
                        .map(|s| num(d, s, "Scale", 1.0))
                        .unwrap_or(1.0);
                    let sc_factor = scale * own_scale;
                    let (mut mn_m, mut mx_m, mn_c, mx_c) = match child_of_class(d, *k, "UISizeConstraint") {
                        Some(sc) => {
                            self.gui.walk_reads.push((sc, self.cur));
                            let min_v = vec2(d, sc, "MinSize", [0.0, 0.0]);
                            let max_v = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                            if min_v[0] <= max_v[0] && min_v[1] <= max_v[1] {
                                let (am, ac) = if vertical { (1, 0) } else { (0, 1) };
                                (
                                    constraint_bound(min_v[am], sc_factor).max(0.0),
                                    constraint_bound(max_v[am], sc_factor),
                                    constraint_bound(min_v[ac], sc_factor).max(0.0),
                                    constraint_bound(max_v[ac], sc_factor),
                                )
                            } else {
                                (0.0, f32::INFINITY, 0.0, f32::INFINITY)
                            }
                        }
                        None => (0.0, f32::INFINITY, 0.0, f32::INFINITY),
                    };
                    let aspect = child_of_class(d, *k, "UIAspectRatioConstraint").map(|ar| {
                        self.gui.walk_reads.push((ar, self.cur));
                        let ratio = num(d, ar, "AspectRatio", 1.0).max(1e-3);
                        let at = enum_u32(eff_prop(d, ar, "AspectType")).unwrap_or(0);
                        let dom = enum_u32(eff_prop(d, ar, "DominantAxis")).unwrap_or(0);
                        // Couple cross constraints into main bounds when aspect ratio links axes.
                        let cross_to_main = |c: f32| if vertical { c / ratio } else { c * ratio };
                        if mn_c > 0.0 {
                            mn_m = mn_m.max(cross_to_main(mn_c));
                        }
                        if mx_c.is_finite() {
                            mx_m = mx_m.min(cross_to_main(mx_c)).max(mn_m);
                        }
                        (ratio, at, dom)
                    });
                    FlexItemMeta { gr, sr, ila, min_main: mn_m, max_main: mx_m, min_cross: mn_c, max_cross: mx_c, aspect }
                }).collect();
                // An item that grows or shrinks along a row and grows on Y is as tall as it
                // is at the width it flexes to, before the lines and their heights are worked out.
                if !vertical && !wraps {
                    let used = sizes.iter().map(|s| s.x).sum::<f32>() + gap * sizes.len().saturating_sub(1) as f32;
                    let free = room_main - used;
                    if free > 0.0 {
                        let gsum: f32 = flex_items.iter().map(|f| f.gr).sum();
                        if gsum > 0.0 {
                            for (i, k) in order.iter().enumerate() {
                                let fi = &flex_items[i];
                                if fi.gr > 0.0 && enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) & 2 != 0 {
                                    let w = (sizes[i].x + free * fi.gr / gsum).clamp(fi.min_main, fi.max_main);
                                    sizes[i].y = if reading {
                                        Sizer::new(d, super::FaceText).height_at_width(*k, w, content, scale, 0)
                                    } else {
                                        Sizer::new(d, &mut *self).height_at_width(*k, w, content, scale, 0)
                                    };
                                }
                            }
                        }
                    } else if free < 0.0 {
                        let wsum: f32 = flex_items.iter().enumerate().map(|(i, f)| sizes[i].x * f.sr).sum();
                        if wsum > 0.0 {
                            for (i, k) in order.iter().enumerate() {
                                let fi = &flex_items[i];
                                if fi.sr > 0.0 && enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) & 2 != 0 {
                                    let w = (sizes[i].x + free * (sizes[i].x * fi.sr) / wsum).clamp(fi.min_main, fi.max_main);
                                    sizes[i].y = if reading {
                                        Sizer::new(d, super::FaceText).height_at_width(*k, w, content, scale, 0)
                                    } else {
                                        Sizer::new(d, &mut *self).height_at_width(*k, w, content, scale, 0)
                                    };
                                }
                            }
                        }
                    }
                }
                let lines = list_lines(&sizes, vertical, wraps, room_main, gap);
                // First pass per line: flex items along the main axis (and update
                // cross sizes for aspect-ratio-constrained items so line heights are exact).
                let mut line_main_sizes: Vec<Vec<f32>> = Vec::with_capacity(lines.len());
                let mut line_across_vec: Vec<f32> = Vec::with_capacity(lines.len());
                let mut line_min_cross: Vec<f32> = Vec::with_capacity(lines.len());
                let mut line_max_cross: Vec<f32> = Vec::with_capacity(lines.len());
                for line in &lines {
                    let idx = line.items.clone();
                    let line_len = idx.len();
                    let line_gaps = gap * line_len.saturating_sub(1) as f32;
                    let mut main_sizes: Vec<f32> = idx
                        .clone()
                        .map(|i| if vertical { sizes[i].y } else { sizes[i].x })
                        .collect();
                    let room = room_main - line.along;
                    let grow_sum: f32 = idx.clone().map(|i| flex_items[i].gr).sum();
                    let shrink_sum: f32 = idx.clone().map(|i| flex_items[i].sr).sum();
                    if room > 0.0 && grow_sum > 0.0 {
                        let mut frozen = vec![false; line_len];
                        for _ in 0..line_len {
                            let cur_sum: f32 = main_sizes.iter().sum();
                            let rem = room_main - line_gaps - cur_sum;
                            if rem <= 1e-4 {
                                break;
                            }
                            let gsum: f32 = (0..line_len)
                                .filter(|&j| !frozen[j])
                                .map(|j| flex_items[idx.start + j].gr)
                                .sum();
                            if gsum <= 0.0 {
                                break;
                            }
                            let mut any_clamped = false;
                            for j in 0..line_len {
                                if frozen[j] {
                                    continue;
                                }
                                let fi = &flex_items[idx.start + j];
                                if fi.gr > 0.0 {
                                    let want = main_sizes[j] + rem * fi.gr / gsum;
                                    if want > fi.max_main {
                                        main_sizes[j] = fi.max_main;
                                        frozen[j] = true;
                                        any_clamped = true;
                                    }
                                }
                            }
                            if !any_clamped {
                                for j in 0..line_len {
                                    if frozen[j] {
                                        continue;
                                    }
                                    let gr = flex_items[idx.start + j].gr;
                                    if gr > 0.0 {
                                        main_sizes[j] += rem * gr / gsum;
                                    }
                                }
                                break;
                            }
                        }
                    } else if room < 0.0 && shrink_sum > 0.0 {
                        let mut frozen = vec![false; line_len];
                        for _ in 0..line_len {
                            let cur_sum: f32 = main_sizes.iter().sum();
                            let overflow = cur_sum + line_gaps - room_main;
                            if overflow <= 1e-4 {
                                break;
                            }
                            let wsum: f32 = (0..line_len)
                                .filter(|&j| !frozen[j])
                                .map(|j| main_sizes[j] * flex_items[idx.start + j].sr)
                                .sum();
                            if wsum <= 0.0 {
                                break;
                            }
                            let mut any_clamped = false;
                            for j in 0..line_len {
                                if frozen[j] {
                                    continue;
                                }
                                let fi = &flex_items[idx.start + j];
                                let w = main_sizes[j] * fi.sr;
                                if w > 0.0 {
                                    let want = main_sizes[j] - overflow * w / wsum;
                                    if want < fi.min_main {
                                        main_sizes[j] = fi.min_main;
                                        frozen[j] = true;
                                        any_clamped = true;
                                    }
                                }
                            }
                            if !any_clamped {
                                for j in 0..line_len {
                                    if frozen[j] {
                                        continue;
                                    }
                                    let w = main_sizes[j] * flex_items[idx.start + j].sr;
                                    if w > 0.0 {
                                        main_sizes[j] -= overflow * w / wsum;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    let mut across = 0.0f32;
                    let mut lmin = 0.0f32;
                    let mut lmax = 0.0f32;
                    for (j, i) in idx.clone().enumerate() {
                        let old_m = if vertical { sizes[i].y } else { sizes[i].x };
                        if vertical {
                            sizes[i].y = main_sizes[j];
                        } else {
                            sizes[i].x = main_sizes[j];
                        }
                        if let Some((ratio, _, _)) = flex_items[i].aspect {
                            if (main_sizes[j] - old_m).abs() > 1e-3 {
                                let derived_c = if vertical {
                                    main_sizes[j] * ratio
                                } else {
                                    main_sizes[j] / ratio
                                }
                                .clamp(flex_items[i].min_cross, flex_items[i].max_cross);
                                if vertical {
                                    sizes[i].x = derived_c;
                                } else {
                                    sizes[i].y = derived_c;
                                }
                            }
                        }
                        let item_c = if vertical { sizes[i].x } else { sizes[i].y };
                        across = across.max(item_c);
                        let item_la = match flex_items[i].ila {
                            0 => line_align,
                            a => a,
                        };
                        if item_la == 4 {
                            lmin = lmin.max(flex_items[i].min_cross);
                            lmax = lmax.max(flex_items[i].max_cross);
                        } else {
                            lmin = lmin.max(item_c);
                            lmax = lmax.max(f32::INFINITY);
                        }
                    }
                    line_main_sizes.push(main_sizes);
                    line_across_vec.push(across);
                    line_min_cross.push(lmin);
                    line_max_cross.push(if lmax > 0.0 { lmax.max(lmin) } else { f32::INFINITY });
                }
                // Across the fill axis: distribute lines (Fill grows AND shrinks respecting
                // per-line min/max constraints; Space* spreads; else cross_align).
                let n_lines_usize = lines.len();
                let n_lines = n_lines_usize as f32;
                let cross_gaps = gap * n_lines_usize.saturating_sub(1) as f32;
                let lines_sum: f32 = line_across_vec.iter().sum();
                let cross_total = lines_sum + cross_gaps;
                let cross_room = room_cross - cross_total;
                let cross_raw = room_cross - lines_sum;
                let (mut cross_at, cross_gap) = if cross_flex == 1 && n_lines_usize > 0 {
                    let avail_cross = (room_cross - cross_gaps).max(0.0);
                    if cross_room > 1e-4 {
                        // Iterative grow across lines respecting per-line max_cross.
                        let mut frozen = vec![false; n_lines_usize];
                        for _ in 0..n_lines_usize {
                            let cur: f32 = line_across_vec.iter().sum();
                            let rem = avail_cross - cur;
                            if rem <= 1e-4 {
                                break;
                            }
                            let active = frozen.iter().filter(|&&f| !f).count();
                            if active == 0 {
                                break;
                            }
                            let share = rem / active as f32;
                            let mut any_clamped = false;
                            for li in 0..n_lines_usize {
                                if frozen[li] {
                                    continue;
                                }
                                let want = line_across_vec[li] + share;
                                if want > line_max_cross[li] {
                                    line_across_vec[li] = line_max_cross[li];
                                    frozen[li] = true;
                                    any_clamped = true;
                                }
                            }
                            if !any_clamped {
                                for li in 0..n_lines_usize {
                                    if !frozen[li] {
                                        line_across_vec[li] += share;
                                    }
                                }
                                break;
                            }
                        }
                    } else if cross_room < -1e-4 {
                        // Iterative shrink across lines respecting per-line min_cross.
                        let mut frozen = vec![false; n_lines_usize];
                        for _ in 0..n_lines_usize {
                            let cur: f32 = line_across_vec.iter().sum();
                            let over = cur - avail_cross;
                            if over <= 1e-4 {
                                break;
                            }
                            let wsum: f32 = (0..n_lines_usize)
                                .filter(|&li| !frozen[li] && line_across_vec[li] > line_min_cross[li] + 1e-4)
                                .map(|li| line_across_vec[li])
                                .sum();
                            if wsum <= 0.0 {
                                break;
                            }
                            let mut any_clamped = false;
                            for li in 0..n_lines_usize {
                                if frozen[li] || line_across_vec[li] <= line_min_cross[li] + 1e-4 {
                                    continue;
                                }
                                let want = line_across_vec[li] - over * line_across_vec[li] / wsum;
                                if want < line_min_cross[li] {
                                    line_across_vec[li] = line_min_cross[li];
                                    frozen[li] = true;
                                    any_clamped = true;
                                }
                            }
                            if !any_clamped {
                                for li in 0..n_lines_usize {
                                    if !frozen[li] && line_across_vec[li] > line_min_cross[li] + 1e-4 {
                                        line_across_vec[li] -= over * line_across_vec[li] / wsum;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    let final_cross_rem = room_cross - (line_across_vec.iter().sum::<f32>() + cross_gaps);
                    let start = if final_cross_rem > 1e-4 {
                        match cross_align {
                            0 => final_cross_rem * 0.5,
                            2 => final_cross_rem,
                            _ => 0.0,
                        }
                    } else {
                        0.0
                    };
                    (start, gap)
                } else {
                    match cross_flex {
                        2 if cross_room > 0.0 && n_lines > 0.0 => {
                            let each = cross_raw / n_lines;
                            if each >= gap { (each * 0.5, each) } else { (cross_room * 0.5, gap) }
                        }
                        2 => (cross_room * 0.5, gap),
                        3 if cross_room > 0.0 && n_lines_usize > 1 => (0.0, cross_raw / (n_lines - 1.0)),
                        3 => (0.0, gap),
                        4 if cross_room > 0.0 && n_lines > 0.0 => {
                            let each = cross_raw / (n_lines + 1.0);
                            if each >= gap { (each, each) } else { (cross_room * 0.5, gap) }
                        }
                        4 => (cross_room * 0.5, gap),
                        _ => (
                            match cross_align {
                                0 => cross_room * 0.5,
                                2 => cross_room,
                                _ => 0.0,
                            },
                            gap,
                        ),
                    }
                };
                let mut acs_main = 0.0f32;
                let mut acs_cross = 0.0f32;
                for (li, line) in lines.iter().enumerate() {
                    let line_across = line_across_vec[li];
                    if li > 0 {
                        acs_cross += gap;
                    }
                    acs_cross += line_across;
                    let idx = line.items.clone();
                    let line_len = idx.len();
                    let count = line_len as f32;
                    let line_gaps = gap * line_len.saturating_sub(1) as f32;
                    let main_sizes = &line_main_sizes[li];
                    let final_items_sum: f32 = main_sizes.iter().sum();
                    let final_along = final_items_sum + line_gaps;
                    acs_main = acs_main.max(final_along);
                    let final_room = room_main - final_along;
                    let raw_free = room_main - final_items_sum;
                    let (main_at, main_gap) = match main_flex {
                        1 => (
                            if final_room > 1e-4 {
                                match main_align {
                                    0 => final_room * 0.5,
                                    2 => final_room,
                                    _ => 0.0,
                                }
                            } else {
                                0.0
                            },
                            gap,
                        ),
                        2 if final_room > 0.0 && count > 0.0 => {
                            let each = raw_free / count;
                            if each >= gap { (each * 0.5, each) } else { (final_room * 0.5, gap) }
                        }
                        2 => (final_room * 0.5, gap),
                        3 if final_room > 0.0 && count > 1.0 => (0.0, raw_free / (count - 1.0)),
                        3 => (0.0, gap),
                        4 if final_room > 0.0 && count > 0.0 => {
                            let each = raw_free / (count + 1.0);
                            if each >= gap { (each, each) } else { (final_room * 0.5, gap) }
                        }
                        4 => (final_room * 0.5, gap),
                        _ => (
                            match main_align {
                                0 => final_room * 0.5,
                                2 => final_room,
                                _ => 0.0,
                            },
                            gap,
                        ),
                    };
                    let mut at = main_at;
                    for i in idx {
                        let s = sizes[i];
                        let (along, across) = if vertical { (s.y, s.x) } else { (s.x, s.y) };
                        let fi = &flex_items[i];
                        let item_la = match fi.ila {
                            0 => line_align,
                            a => a,
                        };
                        let (off, size) = match item_la {
                            4 => {
                                let stretched = line_across.clamp(fi.min_cross, fi.max_cross.max(fi.min_cross));
                                let o = if (line_across - stretched).abs() > 1e-4 {
                                    match cross_align {
                                        0 => (line_across - stretched) * 0.5,
                                        2 => line_across - stretched,
                                        _ => 0.0,
                                    }
                                } else {
                                    0.0
                                };
                                (o, stretched)
                            }
                            2 => ((line_across - across) * 0.5, across),
                            3 => (line_across - across, across),
                            _ => (0.0, across),
                        };
                        let r = if vertical {
                            Rect::from_min_size(
                                Pos2::new(content.left() + cross_at + off, content.top() + at),
                                egui::vec2(size, along),
                            )
                        } else {
                            Rect::from_min_size(
                                Pos2::new(content.left() + at, content.top() + cross_at + off),
                                egui::vec2(along, size),
                            )
                        };
                        placed.insert(order[i], r);
                        at += along + main_gap;
                    }
                    cross_at += line_across + cross_gap;
                }
                let acs = if lines.is_empty() {
                    [0.0, 0.0]
                } else if vertical {
                    [acs_cross, acs_main]
                } else {
                    [acs_main, acs_cross]
                };
                let lay_box = GuiBox { size: acs, ..Default::default() };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            }
        }
        }
        placed
    }

    fn layout_item_size(&mut self, r: Ref, parent: Rect, scale: f32, reading: bool) -> egui::Vec2 {
        if reading {
            Sizer::new(self.input.doc, super::FaceText).own_size(r, parent, scale, 0)
        } else {
            self.own_size(r, parent, scale, 0)
        }
    }

    /// egui font size per Roblox TextSize for a family: Roblox sizes a font so
    /// a line (ascent + descent) is TextSize tall; egui sizes by the em.
    fn em_per_size(&mut self, family: &FontFamily) -> f32 {
        let key = format!("{family:?}");
        if let Some(k) = self.gui.em_ratio.get(&key) {
            return *k;
        }
        let fam = family.clone();
        let line = self
            .ctx
            .fonts_mut(|f| f.row_height(&FontId::new(100.0, fam)))
            / 100.0;
        let k = mech::GUI_FONT_EM_PER_TEXT_SIZE / line.max(0.5);
        self.gui.em_ratio.insert(key, k);
        k
    }

    /// The size of a text object's text, wrapped at `wrap` (AutomaticSize).
    fn measure_text(&mut self, r: Ref, wrap: f32, scale: f32) -> egui::Vec2 {
        let d = self.input.doc;
        let mut text = text_prop(d, r, "Text");
        let is_tb = d.class_of(r).is_some_and(|c| c == "TextBox");
        let is_placeholder = text.is_empty() && is_tb;
        if is_placeholder {
            text = text_prop(d, r, "PlaceholderText");
        }
        if !is_tb || is_placeholder {
            if let Some(loc) = crate::runtime::domains::players_chat::loc::auto_localize(d, r, &text) {
                text = loc;
            }
        }
        let rich = boolp(d, r, "RichText", false) && !(self.gui.focus == Some(r) && d.class_of(r).as_deref() == Some("TextBox"));
        let max_vis = num(d, r, "MaxVisibleGraphemes", -1.0) as i32;
        let font = font_of(d, r);
        let legacy_scale = legacy_text_scale(&font);
        let mut size = num(d, r, "TextSize", 14.0) * scale * legacy_scale;
        if let Some(c) = child_of_class(d, r, "UITextSizeConstraint") {
            size = constrain_font_size(
                size,
                num(d, c, "MinTextSize", 1.0) * scale,
                num(d, c, "MaxTextSize", 100.0) * scale,
            );
        }
        let size = safe_font_size(size);
        if text.is_empty() {
            return egui::vec2(0.0, size);
        }
        let family = self.gui.family(self.ctx, self.input.store, &font);
        let k = self.em_per_size(&family);
        note_text_face(self.ctx, &font, &family, k);
        let lh = num(d, r, "LineHeight", 1.0);
        let mut job = LayoutJob::default();
        let mut has_custom_size = false;
        if rich {
            let mut runs = rich_runs(&text);
            if !is_placeholder && max_vis >= 0 {
                runs = truncate_runs_graphemes(runs, max_vis);
            }
            if runs.iter().all(|run| run.text.is_empty()) {
                return egui::vec2(0.0, size);
            }
            for run in &runs {
                if run.size.is_some() {
                    has_custom_size = true;
                }
                let mut rs = run.size.map(|s| s * scale * legacy_scale).unwrap_or(size);
                if run.smallcaps {
                    rs *= 0.78;
                }
                let rs = safe_font_size(rs);
                let rf = resolve_run_font(&font, run);
                let (fam, em) = if rf == font {
                    (family.clone(), k)
                } else {
                    let fam = self.gui.family(self.ctx, self.input.store, &rf);
                    let em = self.em_per_size(&fam);
                    note_text_face(self.ctx, &rf, &fam, em);
                    (fam, em)
                };
                let shaped = apply_font_ligatures(&fam, &run.text);
                let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * em), fam), Color32::WHITE);
                f.studio_text_size = Some(rs);
                f.line_height = Some(rs * lh);
                job.append(shaped.as_ref(), 0.0, f);
            }
        } else {
            if !is_placeholder && max_vis >= 0 {
                text = textbox::limit_visible_graphemes(&text, max_vis).to_string();
            }
            let shaped = apply_font_ligatures(&family, &text);
            let mut f = TextFormat::simple(FontId::new(safe_font_size(size * k), family), Color32::WHITE);
            f.studio_text_size = Some(size);
            f.line_height = Some(size * lh);
            job.append(shaped.as_ref(), 0.0, f);
        }
        job.wrap.max_width = wrap.max(1.0);
        job.keep_trailing_whitespace = true;
        job.round_output_to_gui = false;
        let g = self.gui.text_fit.layout_now(self.ctx, job);
        let h = if has_custom_size && (lh - 1.0).abs() < 1e-4 {
            g.rect.height().ceil()
        } else {
            text_rows_height(g.rows.len(), size, lh)
        };
        // PlaceholderText supplies line height for AutomaticSize.Y but does not
        // expand AutomaticSize.X past the TextBox's explicit container width.
        egui::vec2(if is_placeholder { 0.0 } else { g.rect.width().ceil() }, h)
    }

    fn content_size(&mut self, r: Ref, size: egui::Vec2, scale: f32, auto: u32, depth: usize) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).content_size(r, size, scale, auto, depth)
    }

    fn content_size_in(&mut self, r: Ref, size: egui::Vec2, scale: f32, auto: u32, depth: usize, room: f32) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).content_size_in(r, size, scale, auto, depth, room)
    }

    fn own_size(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).own_size(r, parent, scale, depth)
    }

    fn own_size_signed(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).own_size_signed(r, parent, scale, depth)
    }
}

/// Measures a text object's text for AutomaticSize (`Walk::measure_text`
/// in the GUI walk, `FaceText` for a script's read between walks).
pub(super) trait AutoText {
    fn measure_text(&mut self, d: &Document, r: Ref, wrap: f32, scale: f32) -> egui::Vec2;
}

impl AutoText for &mut Walk<'_, '_> {
    fn measure_text(&mut self, _: &Document, r: Ref, wrap: f32, scale: f32) -> egui::Vec2 {
        Walk::measure_text(self, r, wrap, scale)
    }
}

type SizerMemoKey = (Ref, u32, u32, u32, u32, u32);

/// The AutomaticSize / Size rules, shared by the GUI walk and by
/// AbsoluteSize reads of objects not laid out yet (`gui::auto_grow_now`).
pub(super) struct Sizer<'d, M> {
    pub d: &'d Document,
    pub m: M,
    /// Per-pass memo of `content_size_in` keyed on `(r, size.x, size.y, scale, auto, room)`
    /// so deeply nested AutomaticSize.XY relayouts stay linear instead of exponential.
    memo: rustc_hash::FxHashMap<SizerMemoKey, egui::Vec2>,
}

impl<'d, M> Sizer<'d, M> {
    pub(super) fn new(d: &'d Document, m: M) -> Self {
        Self { d, m, memo: Default::default() }
    }
}

impl<M: AutoText> Sizer<'_, M> {
    /// What an AutomaticSize object must hold: its text, or its children
    /// (laid out by a UIListLayout, or by their own positions), plus padding.
    pub(super) fn content_size(
        &mut self,
        r: Ref,
        size: egui::Vec2,
        scale: f32,
        auto: u32,
        depth: usize,
    ) -> egui::Vec2 {
        self.content_size_in(r, size, scale, auto, depth, f32::INFINITY)
    }

    /// `content_size`, a TextWrapped text growing on X wrapping at `room`
    /// (the width its parent leaves it).
    pub(super) fn content_size_in(
        &mut self,
        r: Ref,
        size: egui::Vec2,
        scale: f32,
        auto: u32,
        depth: usize,
        room: f32,
    ) -> egui::Vec2 {
        let memo_key = (r, size.x.to_bits(), size.y.to_bits(), scale.to_bits(), auto, room.to_bits());
        if depth > 0 {
            if let Some(&cached) = self.memo.get(&memo_key) {
                return cached;
            }
        }
        let d = self.d;
        let pad = |name: &str, along: f32| {
            let u = child_of_class(d, r, "UIPadding")
                .map(|p| udim(d, p, name))
                .unwrap_or([0.0, 0.0]);
            u[0] * along + u[1] * scale
        };
        let (pl, pr, pt, pb) = (
            pad("PaddingLeft", size.x),
            pad("PaddingRight", size.x),
            pad("PaddingTop", size.y),
            pad("PaddingBottom", size.y),
        );
        let inner = Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2((size.x - pl - pr).max(0.0), (size.y - pt - pb).max(0.0)),
        );
        let mut ext = egui::Vec2::ZERO;
        if d.class_of(r)
            .is_some_and(|c| matches!(c.as_str(), "TextLabel" | "TextButton" | "TextBox"))
        {
            // A wrapped text growing on X grows up to the room its parent
            // leaves, then wraps (Studio: Argon's error message, an
            // AutomaticSize XY TextWrapped label in a ScrollingFrame, wraps in
            // three lines in its 302 px window,
            // checks/plugins/ref/corpus/screens/argon-load-popup.jpg).
            let sz = udim2(d, r, "Size");
            let wrap = if !boolp(d, r, "TextWrapped", false) {
                f32::INFINITY
            } else if auto & 1 != 0 {
                if sz[0] > 0.0 && inner.width() > 0.0 {
                    let avail = (room - pl - pr).max(0.0);
                    if avail.is_finite() { inner.width().min(avail) } else { inner.width() }
                } else {
                    (room - pl - pr).max(inner.width())
                }
            } else {
                inner.width()
            };
            ext = self.m.measure_text(d, r, wrap, scale);
        }
        let kids: Vec<Ref> = children(d, r)
            .into_iter()
            .filter(|c| {
                d.class_of(*c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                    && boolp(d, *c, "Visible", true)
            })
            .collect();
        // Growing on X, its children may take the room its parent leaves
        // it, not its width before growing: a wrapped label sized by Scale
        // in a frame of no width otherwise wrapped a character per line
        // (ExpChat's translation notice). With no bound on that room (the
        // frame measured for its natural size: a flex item before it
        // fills), they take their own: a game details page's title, in
        // an AutomaticSize XY row in a Fill column, wrapped a character per
        // line at the row's 0 width.
        let kid_room = if auto & 1 != 0 {
            if room.is_finite() { (room - pl - pr).max(inner.width()) } else { f32::INFINITY }
        } else {
            inner.width()
        };
        if let Some(lay) = child_of_class(d, r, "UIListLayout") {
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let p = udim(d, lay, "Padding");
            let gap =
                p[0] * if vertical {
                    inner.height()
                } else {
                    inner.width()
                } + p[1] * scale;
            let mut sizes: Vec<egui::Vec2> = kids
                .iter()
                .map(|k| self.auto_child_size(*k, inner, kid_room, scale, auto, depth + 1))
                .collect();
            // A wrapping list breaks at the fill axis' extent — unless that
            // axis is the one growing (nothing to wrap at: one line).
            let main_auto = if vertical { auto & 2 != 0 } else { auto & 1 != 0 };
            let room = if vertical { inner.height() } else { inner.width() };
            let wraps = boolp(d, lay, "Wraps", false) && !main_auto;
            // A row that isn't growing on X fills its width as `place_children`
            // lays it out: the items that flex wider are as tall as they are
            // at their new width.
            if !vertical && !main_auto && !wraps {
                let used = sizes.iter().map(|s| s.x).sum::<f32>() + gap * kids.len().saturating_sub(1) as f32;
                let fill = enum_u32(eff_prop(d, lay, "HorizontalFlex")) == Some(1);
                self.flex_heights(&kids, &mut sizes, inner, room - used, fill, scale, depth + 1);
            }
            let lines = list_lines(&sizes, vertical, wraps, room, gap);
            let along = lines.iter().map(|l| l.along).fold(0.0f32, f32::max);
            let across = lines.iter().map(|l| l.across).sum::<f32>() + gap * lines.len().saturating_sub(1) as f32;
            let e = if vertical {
                egui::vec2(across, along)
            } else {
                egui::vec2(along, across)
            };
            ext = ext.max(e);
        } else if let Some(lay) = child_of_class(d, r, "UIGridLayout") {
            // A grid holds its cells (CellSize, not the children's Size), in
            // as many lines as the fill axis fits (as `children` places them).
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let cell = udim2(d, lay, "CellSize");
            let cp = udim2(d, lay, "CellPadding");
            let (cw, ch) = apply_cell_constraints(
                d,
                lay,
                cell[0] * inner.width() + cell[1] * scale,
                cell[2] * inner.height() + cell[3] * scale,
                scale,
                inner.size(),
            );
            let px = cp[0] * inner.width() + cp[1] * scale;
            let py = cp[2] * inner.height() + cp[3] * scale;
            let n = kids.len();
            if n > 0 {
                let fits = |room: f32, c: f32, p: f32| -> usize {
                    if room.is_finite() && room > 0.0 {
                        (((room + p) / (c + p).max(1e-3) + 0.001).floor() as usize).max(1)
                    } else {
                        n
                    }
                };
                // The fill axis is the one AutomaticSize doesn't grow.
                let mut per_line = if vertical {
                    if auto & 2 != 0 { n } else { fits(inner.height(), ch, py) }
                } else if auto & 1 != 0 {
                    n
                } else {
                    fits(inner.width(), cw, px)
                };
                let max_cells = num(d, lay, "FillDirectionMaxCells", 0.0) as usize;
                if max_cells > 0 {
                    per_line = per_line.min(max_cells);
                }
                let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
                let mut ordered = kids;
                sort_layout_order(d, lay, sort_order, &mut ordered);
                let spans: Vec<(usize, usize)> = ordered
                    .iter()
                    .map(|&k| grid_item_span(d, k, cw, ch, px, py, scale, per_line, vertical))
                    .collect();
                let (cols, rows) = if spans.iter().any(|&(sx, sy)| sx > 1 || sy > 1) {
                    let (_, c, rr) = pack_grid_spans(&spans, per_line, vertical);
                    (c, rr)
                } else {
                    let lines = n.div_ceil(per_line);
                    if vertical {
                        (lines, per_line.min(n))
                    } else {
                        (per_line.min(n), lines)
                    }
                };
                ext = ext.max(egui::vec2(
                    cols as f32 * cw + cols.saturating_sub(1) as f32 * px,
                    rows as f32 * ch + rows.saturating_sub(1) as f32 * py,
                ));
            }
        } else if let Some(lay) = child_of_class(d, r, "UITableLayout") {
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let major_col = (enum_u32(eff_prop(d, lay, "MajorAxis")).unwrap_or(0) == 1) ^ !vertical;
            let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
            let pad = udim2(d, lay, "Padding");
            let pad_x = pad[0] * inner.width() + pad[1] * scale;
            let pad_y = pad[2] * inner.height() + pad[3] * scale;
            let mut strips = kids;
            sort_layout_order(d, lay, sort_order, &mut strips);
            let mut max_minor = 0usize;
            let mut rows_cells: Vec<Vec<egui::Vec2>> = Vec::with_capacity(strips.len());
            for strip in &strips {
                let mut cells: Vec<Ref> = children(d, *strip)
                    .into_iter()
                    .filter(|c| {
                        d.class_of(*c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                            && boolp(d, *c, "Visible", true)
                    })
                    .collect();
                sort_layout_order(d, lay, sort_order, &mut cells);
                let szs: Vec<egui::Vec2> = cells
                    .iter()
                    .map(|c| self.auto_child_size(*c, inner, kid_room, scale, auto, depth + 1))
                    .collect();
                max_minor = max_minor.max(szs.len());
                rows_cells.push(szs);
            }
            let (col_w, row_h) = if major_col {
                let mut cw = vec![0.0f32; rows_cells.len()];
                let mut rh = vec![0.0f32; max_minor];
                for (si, cells) in rows_cells.iter().enumerate() {
                    for (ci, sz) in cells.iter().enumerate() {
                        cw[si] = cw[si].max(sz.x);
                        rh[ci] = rh[ci].max(sz.y);
                    }
                }
                (cw, rh)
            } else {
                let mut cw = vec![0.0f32; max_minor];
                let mut rh = vec![0.0f32; rows_cells.len()];
                for (si, cells) in rows_cells.iter().enumerate() {
                    for (ci, sz) in cells.iter().enumerate() {
                        cw[ci] = cw[ci].max(sz.x);
                        rh[si] = rh[si].max(sz.y);
                    }
                }
                (cw, rh)
            };
            if !rows_cells.is_empty() {
                ext = ext.max(egui::vec2(
                    col_w.iter().sum::<f32>() + pad_x * col_w.len().saturating_sub(1) as f32,
                    row_h.iter().sum::<f32>() + pad_y * row_h.len().saturating_sub(1) as f32,
                ));
            }
        } else {
            for k in kids {
                let s = self.auto_child_size(k, inner, kid_room, scale, auto, depth + 1);
                let p = udim2(d, k, "Position");
                let anchor = anchor_point(d, k);
                let at = egui::vec2(
                    p[0] * inner.width() + p[1] * scale,
                    p[2] * inner.height() + p[3] * scale,
                );
                ext = ext.max(at + egui::vec2(s.x * (1.0 - anchor[0]), s.y * (1.0 - anchor[1])));
            }
        }
        let out = egui::vec2(ext.x + pl + pr, ext.y + pt + pb);
        if depth > 0 {
            self.memo.insert(memo_key, out);
        }
        out
    }

    /// A child's size as its AutomaticSize parent (growing on `auto`'s axes)
    /// measures it: a child sized by Scale on a growing axis would size
    /// itself from the size being worked out, so it counts with what it
    /// holds instead (its own content, the same way down), as Studio sizes
    /// Archimedes' window (an AutomaticSize Y button whose content sits in a
    /// `UDim2.new(1, 0, 1, -20)` frame: Studio shows the whole panel,
    /// checks/plugins/ref/corpus/screens/archimedes-click-main.jpg).
    pub(super) fn auto_child_size(&mut self, k: Ref, inner: Rect, room: f32, scale: f32, auto: u32, depth: usize) -> egui::Vec2 {
        // A parent growing on X leaves its children the room it may grow
        // into, not its width before growing.
        let room_x = if auto & 1 != 0 { room.max(inner.width()) } else { inner.width() };
        let mut s = self.own_size_in_auto(k, inner, scale, depth, auto, room_x).max(egui::Vec2::ZERO);
        if depth >= 24 {
            return s;
        }
        let sz = udim2(self.d, k, "Size");
        let grows = |axis: u32, sc: f32| auto & axis != 0 && sc != 0.0;
        let (gx, gy) = (grows(1, sz[0]), grows(2, sz[2]));
        if gx || gy {
            let axes = (gx as u32) | ((gy as u32) << 1);
            let c = self.content_size_in(k, s, scale, axes, depth, room);
            if gx {
                s.x = s.x.max(c.x);
            }
            if gy {
                s.y = s.y.max(c.y);
            }
        }
        s
    }

    /// A horizontal row's items grown or shrunk by `room` (UIFlexItem's grow/shrink
    /// ratio, or every item when the layout's HorizontalFlex is Fill), and those
    /// growing on Y made as tall as their content is at the new width.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flex_heights(
        &mut self,
        kids: &[Ref],
        sizes: &mut [egui::Vec2],
        parent: Rect,
        room: f32,
        fill: bool,
        scale: f32,
        depth: usize,
    ) {
        let d = self.d;
        if !room.is_finite() || room.abs() <= 1e-4 || kids.is_empty() || depth >= 24 {
            return;
        }
        let ratios: Vec<(f32, f32)> = kids
            .iter()
            .map(|k| match child_of_class(d, *k, "UIFlexItem") {
                Some(item) => flex_ratios(d, item),
                None => if fill { (1.0, 1.0) } else { (0.0, 0.0) },
            })
            .collect();
        let bounds = |k: Ref| -> (f32, f32) {
            if let Some(c) = child_of_class(d, k, "UISizeConstraint") {
                let mn = vec2(d, c, "MinSize", [0.0, 0.0]);
                let mx = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                if mn[0] <= mx[0] && mn[1] <= mx[1] {
                    return (constraint_bound(mn[0], scale).max(0.0), constraint_bound(mx[0], scale));
                }
            }
            (0.0, f32::INFINITY)
        };
        if room > 0.0 {
            let sum: f32 = ratios.iter().map(|r| r.0).sum();
            if sum <= 0.0 {
                return;
            }
            for ((k, s), &(gr, _)) in kids.iter().zip(sizes.iter_mut()).zip(&ratios) {
                if gr > 0.0 {
                    let (mn, mx) = bounds(*k);
                    s.x = (s.x + room * gr / sum).clamp(mn, mx);
                    if enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) & 2 != 0 {
                        s.y = self.height_at_width(*k, s.x, parent, scale, depth);
                    }
                }
            }
        } else {
            let wsum: f32 = sizes.iter().zip(&ratios).map(|(s, &(_, sr))| s.x * sr).sum();
            if wsum <= 0.0 {
                return;
            }
            for ((k, s), &(_, sr)) in kids.iter().zip(sizes.iter_mut()).zip(&ratios) {
                if sr > 0.0 {
                    let (mn, mx) = bounds(*k);
                    s.x = (s.x + room * (s.x * sr) / wsum).clamp(mn, mx);
                    if enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) & 2 != 0 {
                        s.y = self.height_at_width(*k, s.x, parent, scale, depth);
                    }
                }
            }
        }
    }

    /// An AutomaticSize Y object's height when it is `width` wide.
    pub(super) fn height_at_width(&mut self, r: Ref, width: f32, parent: Rect, scale: f32, depth: usize) -> f32 {
        let d = self.d;
        let s = udim2(d, r, "Size");
        let base = s[2] * parent.height() + s[3] * scale;
        let c = self.content_size_in(r, egui::vec2(width, base), scale, 2, depth, width);
        let mut h = base.max(c.y);
        if let Some(sc) = child_of_class(d, r, "UISizeConstraint") {
            let min = vec2(d, sc, "MinSize", [0.0, 0.0]);
            let max = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
            if min[0] <= max[0] && min[1] <= max[1] {
                h = h.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
            }
        }
        let ui_scale = child_of_class(d, r, "UIScale").map_or(1.0, |sc| num(d, sc, "Scale", 1.0));
        h * ui_scale
    }

    /// A GuiObject's size from Size, AutomaticSize and its constraints (and UIScale).
    pub(super) fn own_size(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        self.own_size_signed(r, parent, scale, depth).max(egui::Vec2::ZERO)
    }

    /// `own_size` before negative sizes are clamped: Studio reports those
    /// (AbsoluteSize -1, -1 for a Size of -1 px offset, the box placed with
    /// it; Emitter2D's jitter fix makes them for particles near their end).
    pub(super) fn own_size_signed(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        self.own_size_in_auto(r, parent, scale, depth, 0, parent.width())
    }

    /// `parent_room`: the width the parent may be, for what grows on X in it.
    fn own_size_in_auto(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize, parent_auto: u32, parent_room: f32) -> egui::Vec2 {
        let d = self.d;
        let s = udim2(d, r, "Size");
        // SizeConstraint (RelativeXY 0, RelativeXX 1, RelativeYY 2).
        let (sw, sh) = match enum_u32(eff_prop(d, r, "SizeConstraint")) {
            Some(1) => (parent.width(), parent.width()),
            Some(2) => (parent.height(), parent.height()),
            _ => (parent.width(), parent.height()),
        };
        let mut size = egui::vec2(s[0] * sw + s[1] * scale, s[2] * sh + s[3] * scale);
        let apply_constraints = |size: &mut egui::Vec2| {
            if let Some(c) = child_of_class(d, r, "UISizeConstraint") {
                let min = vec2(d, c, "MinSize", [0.0, 0.0]);
                let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                if min[0] <= max[0] && min[1] <= max[1] {
                    size.x = size.x.clamp(constraint_bound(min[0], scale), constraint_bound(max[0], scale));
                    size.y = size.y.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
                }
            }
            if let Some(c) = child_of_class(d, r, "UIAspectRatioConstraint") {
                let ratio = num(d, c, "AspectRatio", 1.0).max(1e-3);
                let auto_gx = parent_auto & 1 != 0 && s[0] != 0.0;
                let auto_gy = parent_auto & 2 != 0 && s[2] != 0.0;
                let sx = if size.x < 0.0 { -1.0 } else { 1.0 };
                let sy = if size.y < 0.0 { -1.0 } else { 1.0 };
                let (mut ax, mut ay) = (size.x.abs(), size.y.abs());
                if enum_u32(eff_prop(d, c, "AspectType")) == Some(1) {
                    if enum_u32(eff_prop(d, c, "DominantAxis")) == Some(1) {
                        ax = ay * ratio;
                    } else {
                        ay = ax / ratio;
                    }
                    if parent.width() > 0.0 && parent_auto & 1 == 0 && ax > parent.width() {
                        ax = parent.width();
                        ay = ax / ratio;
                    }
                    if parent.height() > 0.0 && parent_auto & 2 == 0 && ay > parent.height() {
                        ay = parent.height();
                        ax = ay * ratio;
                    }
                } else if auto_gy && !auto_gx {
                    ay = ax / ratio;
                } else if auto_gx && !auto_gy {
                    ax = ay * ratio;
                } else if ax / ay.max(1e-3) > ratio {
                    ax = ay * ratio;
                } else {
                    ay = ax / ratio;
                }
                size.x = ax * sx;
                size.y = ay * sy;
            }
        };
        apply_constraints(&mut size);
        // AutomaticSize: None 0, X 1, Y 2, XY 3 (runs after UISizeConstraint/AspectRatio, matching Studio).
        let auto = enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0);
        if auto != 0 && depth < 24 {
            let px = udim2(d, r, "Position");
            let anchor = anchor_point(d, r);
            let pos_x = px[0] * parent.width() + px[1] * scale;
            let room = if anchor[0] > 0.5 {
                pos_x / anchor[0]
            } else {
                (parent_room - pos_x) / (1.0 - anchor[0]).max(1e-3)
            }
            .min(parent_room)
            .max(0.0);
            let room = match child_of_class(d, r, "UISizeConstraint") {
                Some(c) if auto & 1 != 0 => {
                    let min = vec2(d, c, "MinSize", [0.0, 0.0]);
                    let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                    if min[0] <= max[0] && min[1] <= max[1] {
                        room.min(constraint_bound(max[0], scale))
                    } else {
                        room
                    }
                }
                _ => room,
            };
            let old_x = size.x;
            let c = self.content_size_in(r, size, scale, auto, depth, room);
            if auto & 1 != 0 {
                size.x = size.x.max(c.x);
            }
            if auto == 3 && size.x > old_x {
                let c = self.content_size_in(r, size, scale, 2, depth, size.x);
                size.y = size.y.max(c.y);
            } else if auto & 2 != 0 {
                size.y = size.y.max(c.y);
            }
        }
        if let Some(sc) = child_of_class(d, r, "UIScale") {
            size *= num(d, sc, "Scale", 1.0);
        }
        size
    }
}

impl Walk<'_, '_> {
    /// What a memo depends on besides the document: where and how the walk
    /// reaches the object.
    fn memo_key(&self, parent: Rect, laid: Option<Rect>, dn: &Down) -> [u32; 28] {
        let l = laid.unwrap_or(Rect::NOTHING);
        [
            parent.min.x, parent.min.y, parent.max.x, parent.max.y,
            laid.is_some() as u32 as f32, l.min.x, l.min.y, l.max.x, l.max.y,
            dn.aff.m[0], dn.aff.m[1], dn.aff.m[2], dn.aff.m[3], dn.aff.t[0], dn.aff.t[1],
            dn.clip.min.x, dn.clip.min.y, dn.clip.max.x, dn.clip.max.y,
            dn.alpha, dn.tint[0], dn.tint[1], dn.tint[2], dn.scale, dn.z as f32,
            self.global_z as u32 as f32, self.abs_offset[0], self.abs_offset[1],
        ]
        .map(f32::to_bits)
    }

    fn lens(&self) -> [usize; 6] {
        [
            self.items.len(),
            self.hits.len(),
            self.boxes.len(),
            self.gui.walk_reads.len(),
            self.gui.walk_kids.len(),
            self.gui.walk_vf_meta.len(),
        ]
    }

    /// Ends the innermost memo's current run of own pieces.
    fn close_own(&mut self) {
        let lens = self.lens();
        let Some(top) = self.rec.last_mut() else { return };
        if lens != top.start {
            let s = top.start;
            top.segs.push(Seg::Own {
                items: self.items[s[0]..].to_vec(),
                hits: self.hits[s[1]..].to_vec(),
                boxes: self.boxes[s[2]..].to_vec(),
                reads: self.gui.walk_reads[s[3]..].to_vec(),
                kids: self.gui.walk_kids[s[4]..].to_vec(),
                vfs: self.gui.walk_vf_meta[s[5]..].to_vec(),
            });
        }
        top.start = lens;
    }

    /// A child GuiObject: from its memo when it has a valid one, else walked
    /// (and its memo written, unless something it drew changes by itself).
    pub(super) fn object_memo(&mut self, k: Ref, parent: Rect, laid: Option<Rect>, dn: Down) {
        if self.replaying == 0 {
            self.close_own();
            if let Some(top) = self.rec.last_mut() {
                top.segs.push(Seg::Child { r: k, parent, laid, dn });
            }
        }
        let key = self.memo_key(parent, laid, &dn);
        let memo_hit = !self.gui.memo_off
            && self.gui.rot_clips.is_empty()
            && self.gui.memo.get(&k).is_some_and(|m| {
                m.key == key
                    && m.segs.iter().all(|s| match s {
                        Seg::Own { vfs, .. } => vfs
                            .iter()
                            .all(|&(r, size, id)| self.gui.vf_tex.get(&r) == Some(&(id, size))),
                        Seg::Child { .. } => true,
                    })
            });
        if memo_hit {
            let m = self.gui.memo.remove(&k).unwrap();
            self.replaying += 1;
            for s in &m.segs {
                match s {
                    Seg::Own { items, hits, boxes, reads, kids, vfs } => {
                        for it in items {
                            self.seq += 1;
                            let mut it = it.clone();
                            it.seq = self.seq;
                            self.items.push(it);
                        }
                        self.hits.extend(hits.iter().cloned());
                        for (r, b) in boxes {
                            self.gui.layout.insert(*r, *b);
                            self.boxes.push((*r, *b));
                        }
                        self.gui.walk_reads.extend_from_slice(reads);
                        self.gui.walk_kids.extend_from_slice(kids);
                        for &(r, size, id) in vfs {
                            self.gui.walk_vfs.push(r);
                            self.gui.walk_vf_meta.push((r, size, id));
                            self.gui.vf_live.insert(r);
                            self.gui.vf_size.insert(r, size);
                            self.gui.vf_walked.insert(r, Some(id));
                        }
                    }
                    Seg::Child { r, parent, laid, dn } => self.object_memo(*r, *parent, *laid, *dn),
                }
            }
            self.replaying -= 1;
            self.gui.memo.insert(k, m);
            self.gui.memo_hits += 1;
        } else {
            let replaying = std::mem::replace(&mut self.replaying, 0);
            let lens = self.lens();
            self.rec.push(Rec { start: lens, segs: Vec::new(), no_cache: self.gui.no_cache.take() });
            let cur = std::mem::replace(&mut self.cur, k);
            let waiting = std::mem::replace(&mut self.gui.walk_cur, Some(k));
            self.object(k, parent, laid, dn);
            self.gui.walk_cur = waiting;
            self.cur = cur;
            self.close_own();
            let rec = self.rec.pop().unwrap();
            if self.gui.no_cache.is_none() && self.gui.rot_clips.is_empty() {
                self.gui.memo.insert(k, Memo { key, segs: rec.segs });
            } else {
                self.gui.memo.remove(&k);
            }
            self.gui.no_cache = rec.no_cache.or(self.gui.no_cache);
            self.replaying = replaying;
            self.gui.memo_walks += 1;
        }
        if self.replaying == 0 {
            let lens = self.lens();
            if let Some(top) = self.rec.last_mut() {
                top.start = lens;
            }
        }
    }

    fn object(&mut self, r: Ref, parent: Rect, laid: Option<Rect>, dn: Down) {
        fn is_ui_modifier(class: &str) -> bool {
            matches!(class, "Path2D" | "ParticleEmitter2D") || doc::is_a(class, "UIBase")
        }
        let d = self.input.doc;
        let Some(class) = d.class_of(r).map(|c| c.to_string()) else {
            return;
        };
        if !boolp(d, r, "Visible", true) {
            return;
        }
        self.gui.walk_kids.push(r);
        let signed = self.own_size_signed(r, parent, dn.scale, 0);
        // Normalize negative Size axes for painting and hit-testing (e.g.
        // Load Character Lite's Exit button uses Size = UDim2.new(0, -30, 0, 30))
        // while preserving signed `AbsoluteSize` / `AbsolutePosition` below.
        let (rect, abs_min, abs_size) = match laid {
            // Layouts own both position and size (UIGridLayout overrides Size).
            Some(l) => (l, l.min, l.size()),
            None => {
                let p = udim2(d, r, "Position");
                let anchor = anchor_point(d, r);
                let at = Pos2::new(
                    parent.left() + p[0] * parent.width() + p[1] * dn.scale,
                    parent.top() + p[2] * parent.height() + p[3] * dn.scale,
                );
                let origin = Pos2::new(
                    at.x - anchor[0] * signed.x,
                    at.y - anchor[1] * signed.y,
                );
                (Rect::from_two_pos(origin, origin + signed), origin, signed)
            }
        };
        // An object a UIListLayout / UIGridLayout places doesn't turn
        // [verified: Studio, AbsoluteRotation 0 for a Rotation 45 child of a
        // list or grid, 45 for its unlaid sibling; a game's overhead
        // streak icon stood tilted].
        let rot = if laid.is_some() { 0.0 } else { num(d, r, "Rotation", 0.0) };
        let mut me = dn;
        me.scale *= child_of_class(d, r, "UIScale")
            .map(|s| num(d, s, "Scale", 1.0))
            .unwrap_or(1.0);
        if self.global_z {
            me.z = num(d, r, "ZIndex", 1.0) as i32;
        }
        if rot.abs() > 1e-3 {
            me.aff = Aff::rotate_about(rect.center(), rot).then(&dn.aff);
        }
        me.turn += rot;
        let is_canvas_group = class == "CanvasGroup";
        let group_t = if is_canvas_group { num(d, r, "GroupTransparency", 0.0).clamp(0.0, 1.0) } else { 0.0 };
        let group_c = if is_canvas_group { color(d, r, "GroupColor3", [1.0, 1.0, 1.0]) } else { [1.0, 1.0, 1.0] };
        let outer_me = me;
        // Wholly outside its clip (and unturned): nothing of its own shows,
        // so its own drawing is skipped; its box, hits, text bounds and
        // children are still worked out (mech::GUI_CULL_MARGIN leaves room
        // for what draws past the box: text overflow, shadows).
        let culled = me.aff.is_id()
            && !rect.expand(mech::GUI_CULL_MARGIN * me.scale).intersects(dn.clip)
            && child_of_class(d, r, "UIStroke").is_none();
        // Record only UI modifiers (and nested modifiers such as a UIStroke's
        // UIGradient), not non-UI subtrees like a ViewportFrame's 3D WorldModel
        // or script/Folder children (handled by `children()`). Culled objects
        // skip painting and never sample UIGradient, so off-screen shimmers
        // do not re-walk the ScreenGui every frame.
        if let Some(inst) = d.dom.get_by_ref(r) {
            for &c in inst.children() {
                let Some(k) = d.class_of(c) else { continue };
                if doc::is_a(&k, "GuiObject") || k == "Folder" || !is_ui_modifier(&k) {
                    continue;
                }
                if culled && k == "UIGradient" {
                    continue;
                }
                self.gui.walk_reads.push((c, r));
                if matches!(k.as_str(), "UIStroke" | "UIShadow" | "Path2D" | "UIGridLayout") {
                    if let Some(ci) = d.dom.get_by_ref(c) {
                        self.gui.walk_kids.push(c);
                        for &x in ci.children() {
                            if d.class_of(x).is_some_and(|xk| is_ui_modifier(&xk)) {
                                self.gui.walk_reads.push((x, r));
                            }
                        }
                    }
                }
            }
        }
        // Studio's box under turned ancestors: its centre turned with them,
        // the size unturned; AbsoluteRotation is every Rotation summed.
        // (a negative size is reported, and places the box, as in Studio)
        let centre = dn.aff.apply(abs_min + abs_size * 0.5);
        let mut gb = GuiBox {
            pos: [
                centre.x - abs_size.x * 0.5 + self.abs_offset[0],
                centre.y - abs_size.y * 0.5 + self.abs_offset[1],
            ],
            size: [abs_size.x, abs_size.y],
            rot: dn.turn + rot,
            ..Default::default()
        };

        let items_before = self.items.len();
        // Per-corner UICorner radii `[TL, TR, BR, BL]` in canvas pixels.
        let mut corner: Option<[f32; 4]> = child_of_class(d, r, "UICorner").map(|c| {
            let base = udim(d, c, "CornerRadius");
            let short = rect.width().min(rect.height());
            let keys = ["TopLeftRadius", "TopRightRadius", "BottomRightRadius", "BottomLeftRadius"];
            std::array::from_fn(|i| {
                let u = match eff_prop(d, c, keys[i]) {
                    Some(Variant::UDim(u)) => [u.scale, u.offset as f32],
                    _ => base,
                };
                (u[0] * short + u[1] * me.scale).max(0.0)
            })
        });
        let is_button = doc::is_a(&class, "GuiButton");
        let frame_style = if class == "Frame" {
            rustudio_render::scene::enum_u32(eff_prop(d, r, "Style")).unwrap_or(0)
        } else {
            0
        };
        let button_style = if is_button {
            rustudio_render::scene::enum_u32(eff_prop(d, r, "Style")).unwrap_or(0)
        } else {
            0
        };
        if frame_style == 3 && corner.is_none() {
            corner = Some([8.0 * me.scale; 4]);
        }
        let corner_arr = corner.unwrap_or([0.0; 4]);
        let has_corner = corner_arr.iter().any(|&rad| rad >= 0.5);
        let gradient = child_of_class(d, r, "UIGradient");
        let has_tint = (group_c[0] - 1.0).abs() > 1e-3
            || (group_c[1] - 1.0).abs() > 1e-3
            || (group_c[2] - 1.0).abs() > 1e-3;
        // CanvasGroup offscreen compositing: composite background + children at
        // full opacity into a single buffer when GroupTransparency > 0,
        // GroupColor3 tints the group, UICorner clips children, or a UIGradient
        // tints/fades the group as a whole.
        let offscreen_canvas = is_canvas_group
            && !culled
            && rect.width() > 0.0
            && rect.height() > 0.0
            && (group_t > 1e-3 || has_tint || has_corner || gradient.is_some());
        if is_canvas_group && !offscreen_canvas {
            me.alpha *= 1.0 - group_t;
            me.tint = [me.tint[0] * group_c[0], me.tint[1] * group_c[1], me.tint[2] * group_c[2]];
        }
        // UIBlur: what's behind, blurred, under the object's own background.
        if !culled {
            self.blur(r, rect, &me);
        }
        // UIShadow: outer drop shadows, behind the background.
        if !culled {
            let shadow_me = if offscreen_canvas {
                Down {
                    alpha: outer_me.alpha * (1.0 - group_t),
                    tint: [outer_me.tint[0] * group_c[0], outer_me.tint[1] * group_c[1], outer_me.tint[2] * group_c[2]],
                    ..outer_me
                }
            } else {
                me
            };
            self.shadow(r, rect, corner_arr, &shadow_me);
        }
        // Start recording offscreen CanvasGroup sub-items if needed, isolating
        // `self.items` and `self.rec` so child memos never invalidate outer `Rec` offsets.
        let cg_saved = offscreen_canvas.then(|| {
            (
                std::mem::take(&mut self.items),
                std::mem::take(&mut self.rec),
                self.gui.walk_reads.len(),
                self.gui.walk_kids.len(),
                std::mem::take(&mut self.gui.rot_clips),
                self.gui.rot_clips_arc.take(),
            )
        });
        let cg_hits_start = self.hits.len();
        let draw_me = if offscreen_canvas {
            Down {
                aff: Aff::ID,
                clip: rect,
                alpha: 1.0,
                tint: [1.0; 3],
                scale: me.scale,
                z: me.z,
                turn: 0.0,
            }
        } else {
            me
        };
        let mut bg_t = num(d, r, "BackgroundTransparency", 0.0);
        let mut bg = color(d, r, "BackgroundColor3", [1.0, 1.0, 1.0]);
        let has_drag_detector = child_of_class(d, r, "UIDragDetector")
            .is_some_and(|dd| boolp(d, dd, "Enabled", true));
        let btn_pressed = is_button && self.gui.pressed.is_some_and(|(p, _)| p == r);
        let btn_hovered = is_button && self.gui.hovered.contains(&r);
        if is_button && button_style == 0 && !has_drag_detector && boolp(d, r, "AutoButtonColor", true) {
            if btn_pressed {
                let k = mech::GUI_BUTTON_PRESS_LIGHTEN;
                bg = [
                    bg[0] + (1.0 - bg[0]) * k,
                    bg[1] + (1.0 - bg[1]) * k,
                    bg[2] + (1.0 - bg[2]) * k,
                ];
            } else if btn_hovered {
                let k = mech::GUI_BUTTON_HOVER_DARKEN;
                bg = [bg[0] * (1.0 - k), bg[1] * (1.0 - k), bg[2] * (1.0 - k)];
            }
        }
        // Frame.Style 1..=6 (ChatBlue, RobloxSquare, RobloxRound, ChatGreen, ChatRed, DropShadow):
        // 9-sliced textures replace BackgroundColor3 and BorderSizePixel.
        let chat_style = matches!(frame_style, 1 | 4 | 5);
        let drop_shadow_style = frame_style == 6;
        let has_frame_style = matches!(frame_style, 1..=6);
        if has_frame_style {
            if !culled {
                self.styled_frame(frame_style, rect, &draw_me);
            }
            bg_t = 1.0;
        }
        if matches!(button_style, 1..=5) && !has_drag_detector {
            if !culled {
                let auto_color = boolp(d, r, "AutoButtonColor", true);
                let btn_active = boolp(d, r, "Active", true);
                let btn_selected = boolp(d, r, "Selected", false);
                self.styled_button(
                    button_style,
                    rect,
                    btn_active,
                    btn_selected,
                    auto_color && btn_hovered,
                    auto_color && btn_pressed,
                    &draw_me,
                );
            }
            bg_t = 1.0;
        }
        // A ViewportFrame's background is inside its image (vf_render.rs).
        if class == "ViewportFrame" {
            bg_t = 1.0;
        }
        let text_class = matches!(class.as_str(), "TextLabel" | "TextButton" | "TextBox");
        // UIStrokes: a text object's first Contextual stroke outlines its text;
        // every other stroke borders the box (ZIndex ascending).
        let mut text_stroke = None;
        let mut border_strokes: Vec<BorderStroke> = Vec::new();
        for s in children(d, r) {
            if d.class_of(s).is_none_or(|k| k != "UIStroke") || !boolp(d, s, "Enabled", true) {
                continue;
            }
            if text_class && enum_u32(eff_prop(d, s, "ApplyStrokeMode")).unwrap_or(0) == 0 {
                text_stroke.get_or_insert(s);
                continue;
            }
            if let Some(b) = BorderStroke::read(d, s, rect, me.scale) {
                border_strokes.push(b);
            }
        }
        border_strokes.sort_by_key(|b| b.z);
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        let border = num(d, r, "BorderSizePixel", 0.0) * me.scale;
        // BorderMode: Outline 0, Middle 1, Inset 2.
        let border_mode = enum_u32(eff_prop(d, r, "BorderMode")).unwrap_or(0);
        let border_active = border > 0.0 && corner.is_none() && !has_frame_style && !matches!(button_style, 1..=5);
        let border_inset = if border_active {
            match border_mode {
                1 => border * 0.5,
                2 => border,
                _ => 0.0,
            }
        } else {
            0.0
        };
        if !culled && bg_t < 1.0 && rect.width() > 0.0 && rect.height() > 0.0 {
            let a = (1.0 - bg_t) * draw_me.alpha;
            let tint = draw_me.tint;
            let bg_has_corner = has_corner && !offscreen_canvas;
            let seam_overlap = if bg_has_corner || !draw_me.aff.is_id() {
                border_strokes
                    .iter()
                    .filter(|b| b.transparency <= 0.01 && (b.shift - b.th * 0.5).abs() < 0.01)
                    .map(|b| (0.5 * feather).min(b.th * 0.5))
                    .fold(0.0, f32::max)
            } else {
                0.0
            };
            let mut fill_rect = if seam_overlap > 0.0 { rect.expand(seam_overlap) } else { rect };
            let mut bg_me = draw_me;
            // SafeAreaCompatibility.FullscreenExtension.
            if draw_me.aff.is_id() && !has_corner && !offscreen_canvas {
                if let Some((safe_c, screen_c)) = self.fullscreen_ext {
                    if rect.min.x <= safe_c.min.x + 1.0
                        && rect.min.y <= safe_c.min.y + 1.0
                        && rect.max.x >= safe_c.max.x - 1.0
                        && rect.max.y >= safe_c.max.y - 1.0
                    {
                        fill_rect = fill_rect.union(screen_c);
                        bg_me.clip = draw_me.clip.union(screen_c);
                    }
                }
            }
            let fill_r = if bg_has_corner {
                clamp_corner_radii(rect, corner_arr).map(|base| {
                    if base >= 0.5 { base + seam_overlap } else { 0.0 }
                })
            } else {
                [0.0; 4]
            };
            let fill_feather = if bg_has_corner || !draw_me.aff.is_id() { feather } else { 0.0 };
            let bg_grad = if offscreen_canvas { None } else { gradient };
            let mesh = match bg_grad {
                Some(g) => {
                    let gr = Grad::new(d, g, rect);
                    let f = |p: Pos2| {
                        let (c, t) = gr.at(p);
                        rgba(
                            [
                                bg[0] * c[0] * tint[0],
                                bg[1] * c[1] * tint[1],
                                bg[2] * c[2] * tint[2],
                            ],
                            a * (1.0 - t),
                        )
                    };
                    let shape = if bg_has_corner {
                        fill_rounded_aa_mesh_radii(
                            fill_rect,
                            fill_r,
                            fill_feather,
                            None,
                            egui::TextureId::default(),
                            &|_| Color32::WHITE,
                            true,
                        )
                    } else {
                        quad_mesh(
                            fill_rect,
                            Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV),
                            egui::TextureId::default(),
                            &|_| Color32::WHITE,
                            1,
                        )
                    };
                    gr.mesh(shape, &f)
                }
                None => {
                    let c = rgba([bg[0] * tint[0], bg[1] * tint[1], bg[2] * tint[2]], a);
                    fill_rounded_aa_mesh_radii(
                        fill_rect,
                        fill_r,
                        fill_feather,
                        None,
                        egui::TextureId::default(),
                        &|_| c,
                        false,
                    )
                }
            };
            self.push(Shape::Mesh(mesh.into()), &bg_me);
            // BorderSizePixel with BorderMode (Outline 0, Middle 1, Inset 2), tinted by me.tint.
            if border_active {
                let bc_raw = color(d, r, "BorderColor3", [0.0, 0.0, 0.0]);
                let bc = rgba([bc_raw[0] * tint[0], bc_raw[1] * tint[1], bc_raw[2] * tint[2]], a);
                let (inner_b, outer_b) = match border_mode {
                    1 => (collapse_inverted(rect.shrink(border * 0.5)), rect.expand(border * 0.5)),
                    2 => (collapse_inverted(rect.shrink(border)), rect),
                    _ => (rect, rect.expand(border)),
                };
                for s in [
                    Rect::from_min_max(outer_b.min, Pos2::new(outer_b.max.x, inner_b.min.y)),
                    Rect::from_min_max(Pos2::new(outer_b.min.x, inner_b.max.y), outer_b.max),
                    Rect::from_min_max(
                        Pos2::new(outer_b.min.x, inner_b.min.y),
                        Pos2::new(inner_b.min.x, inner_b.max.y),
                    ),
                    Rect::from_min_max(
                        Pos2::new(inner_b.max.x, inner_b.min.y),
                        Pos2::new(outer_b.max.x, inner_b.max.y),
                    ),
                ] {
                    if s.width() > 0.0 && s.height() > 0.0 {
                        self.push(
                            Shape::Mesh(
                                fill_mesh(
                                    &[
                                        s.left_top(),
                                        s.right_top(),
                                        s.right_bottom(),
                                        s.left_bottom(),
                                    ],
                                    &|_| bc,
                                )
                                .into(),
                            ),
                            &draw_me,
                        );
                    }
                }
            }
        }
        if !culled && matches!(class.as_str(), "ImageLabel" | "ImageButton") {
            self.image(r, rect, &draw_me, gradient, corner, btn_hovered, btn_pressed);
        }
        // VideoFrame / VideoDisplay: the video's current frame (media domain).
        if !culled && matches!(class.as_str(), "VideoFrame" | "VideoDisplay") {
            self.image(r, rect, &draw_me, gradient, corner, false, false);
        }
        if !culled && class == "ViewportFrame" {
            self.viewport_frame(r, rect, &draw_me, corner, gradient);
        }
        if text_class {
            let text_base = if border_inset > 0.0 { collapse_inverted(rect.shrink(border_inset)) } else { rect };
            let text_rect = padded(d, r, text_base, me.scale);
            let fill_grad = (!culled).then(|| gradient.map(|g| Grad::new(d, g, rect))).flatten();
            let drawn_before = self.items.len();
            let seq_before = self.seq;
            let (tb, fits) = self.text(r, &class, text_rect, &draw_me, text_stroke, fill_grad, rect);
            if culled {
                self.items.truncate(drawn_before);
                self.seq = seq_before;
            }
            gb.text = tb;
            gb.text_fits = fits;
        }
        // UIShadow with Inset = true: inner shadows over background/content, clipped to rounded rect.
        if !culled {
            self.shadow_inset(r, rect, corner_arr, &draw_me);
        }
        // Border strokes go over the object's own content (image, text) and under its children.
        if !offscreen_canvas {
            for b in &border_strokes {
                self.border_stroke(b, rect, corner_arr, feather, &me);
            }
        }
        // ParticleEmitter2D children, over the object, under its children.
        self.particles(r, rect, &draw_me);
        // GuiService.SelectedCoreObject / SelectedObject (keyboard / gamepad selection).
        if !offscreen_canvas {
            if let Some((sel, is_core)) = self.selected_object() {
                if sel == r {
                    self.draw_selection_cursor(r, is_core, rect, corner, feather, &me);
                }
            }
        }

        let interactable = boolp(d, r, "Interactable", true);
        let textbox = interactable && class == "TextBox";
        let scrolling = class == "ScrollingFrame";
        let scrolling_enabled = interactable && scrolling && boolp(d, r, "ScrollingEnabled", true);
        let page_layout = interactable
            .then(|| {
                child_of_class(d, r, "UIPageLayout").and_then(|pl| {
                    let wheel = boolp(d, pl, "ScrollWheelInputEnabled", true);
                    let touch = boolp(d, pl, "TouchInputEnabled", true);
                    let vertical = enum_u32(eff_prop(d, pl, "FillDirection")).unwrap_or(0) == 1;
                    (wheel || touch).then_some((pl, wheel, touch, vertical))
                })
            })
            .flatten();
        let active = boolp(d, r, "Active", false);
        let draggable = interactable && active && boolp(d, r, "Draggable", false);
        let scroll_vpos = if scrolling { enum_u32(eff_prop(d, r, "VerticalScrollBarPosition")).unwrap_or(0) } else { 0 };
        let scroll_th = if scrolling {
            let th_raw = num(d, r, "ScrollBarThickness", 12.0);
            if (me.scale - 1.0).abs() > 1e-4 && th_raw > 0.0 {
                (th_raw * me.scale).round().max(1.0)
            } else {
                th_raw * me.scale
            }
        } else {
            0.0
        };
        if !self.input.playing || interactable || active {
            self.hits.push(LocalHit {
                z: me.z,
                r,
                rect,
                aff: me.aff,
                clip: (dn.clip != Rect::EVERYTHING).then_some(dn.clip),
                corner: clamp_corner_radii(rect, corner_arr),
                button: interactable && is_button,
                textbox,
                sink: (interactable && (is_button || textbox)) || active,
                scrolling: scrolling_enabled,
                scroll_left: scroll_vpos == 1,
                scroll_thickness: scroll_th,
                page_layout,
                drag: draggable || (interactable && has_drag_detector),
                painted: self.items.len() > items_before || offscreen_canvas,
            });
        }
        if textbox {
            self.chat_pill_hit(d, r);
        }
        self.gui.layout.insert(r, gb);
        self.boxes.push((r, gb));

        // Children: inside the border inset + padding; clipped by ClipsDescendants (not when turned).
        let child_base = if border_inset > 0.0 { collapse_inverted(rect.shrink(border_inset)) } else { rect };
        let mut content = padded(d, r, child_base, me.scale);
        if chat_style {
            content = content.shrink(17.0 * me.scale);
        } else if drop_shadow_style {
            content = content.shrink(8.0 * me.scale);
        } else if matches!(button_style, 3..=5) {
            content = content.shrink2(egui::vec2(8.0 * me.scale, 4.0 * me.scale));
        } else if matches!(button_style, 1 | 2) {
            content = content.shrink(6.0 * me.scale);
        }
        let mut child_me = draw_me;
        let mut rot_clip_restore: Option<(usize, Option<Arc<[[f32; 3]]>>)> = None;
        if boolp(d, r, "ClipsDescendants", false) || scrolling || is_canvas_group {
            let mut clip_box = rect;
            if !offscreen_canvas {
                if let Some((safe_c, screen_c)) = self.fullscreen_ext {
                    if rect.min.x <= safe_c.min.x + 1.0
                        && rect.min.y <= safe_c.min.y + 1.0
                        && rect.max.x >= safe_c.max.x - 1.0
                        && rect.max.y >= safe_c.max.y - 1.0
                    {
                        clip_box = clip_box.union(screen_c);
                    }
                }
            }
            if child_me.aff.is_id() {
                child_me.clip = child_me.clip.intersect(clip_box);
            } else {
                let prev_len = self.gui.rot_clips.len();
                let prev_arc = self.gui.rot_clips_arc.clone();
                let pts = [
                    child_me.aff.apply(clip_box.left_top()),
                    child_me.aff.apply(clip_box.right_top()),
                    child_me.aff.apply(clip_box.right_bottom()),
                    child_me.aff.apply(clip_box.left_bottom()),
                ];
                let center = Pos2::new(
                    (pts[0].x + pts[1].x + pts[2].x + pts[3].x) * 0.25,
                    (pts[0].y + pts[1].y + pts[2].y + pts[3].y) * 0.25,
                );
                for k in 0..4 {
                    let a = pts[k];
                    let b = pts[(k + 1) % 4];
                    let (mut nx, mut ny) = (-(b.y - a.y), b.x - a.x);
                    let len = (nx * nx + ny * ny).sqrt();
                    if len > 1e-6 {
                        nx /= len;
                        ny /= len;
                        let mut d = -(nx * a.x + ny * a.y);
                        if nx * center.x + ny * center.y + d < 0.0 {
                            nx = -nx;
                            ny = -ny;
                            d = -d;
                        }
                        self.gui.rot_clips.push([nx, ny, d]);
                    }
                }
                self.gui.rot_clips_arc = (!self.gui.rot_clips.is_empty()).then(|| Arc::from(self.gui.rot_clips.as_slice()));
                rot_clip_restore = Some((prev_len, prev_arc));
            }
        }
        if scrolling {
            // CanvasSize.Scale multiplies the ScrollingFrame's parent content size.
            let cs = match eff_prop(d, r, "CanvasSize") {
                Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
                _ => [0.0, 0.0, 2.0, 0.0],
            };
            let mut raw = egui::vec2(
                cs[0] * parent.width() + cs[1] * me.scale,
                cs[2] * parent.height() + cs[3] * me.scale,
            );
            let acs = enum_u32(eff_prop(d, r, "AutomaticCanvasSize")).unwrap_or(0);
            let held = if acs != 0 {
                self.content_size_in(r, rect.size(), me.scale, acs, 0, rect.width())
            } else {
                egui::Vec2::ZERO
            };
            if acs & 1 != 0 {
                raw.x = raw.x.max(held.x);
            }
            if acs & 2 != 0 {
                raw.y = raw.y.max(held.y);
            }
            let th = scroll_th;
            // ScrollingFrame reserves ScrollBarThickness + BorderSizePixel (default 1 px).
            let sf_border = num(d, r, "BorderSizePixel", 1.0).max(0.0);
            let gutter = if th > 0.0 { th + sf_border * me.scale } else { 0.0 };
            // ScrollingDirection: X 1, Y 2, XY 4 (default).
            let sd = enum_u32(eff_prop(d, r, "ScrollingDirection")).unwrap_or(4);
            let can_x = sd != 2;
            let can_y = sd != 1;
            // Coupled scrollbar visibility: showing one bar shrinks the orthogonal window
            // by `gutter`, which can push the other axis over its window too.
            let mut show_v = can_y && raw.y > rect.height() + 0.5;
            let mut show_h = can_x && raw.x > rect.width() + 0.5;
            if show_v && !show_h && can_x && raw.x > (rect.width() - gutter).max(0.0) + 0.5 {
                show_h = true;
            }
            if show_h && !show_v && can_y && raw.y > (rect.height() - gutter).max(0.0) + 0.5 {
                show_v = true;
            }
            // ScrollBarInset: None 0, ScrollBar 1, Always 2.
            let vi = enum_u32(eff_prop(d, r, "VerticalScrollBarInset")).unwrap_or(0);
            let hi = enum_u32(eff_prop(d, r, "HorizontalScrollBarInset")).unwrap_or(0);
            let vpos = scroll_vpos; // Right 0, Left 1
            let inset_v = if vi == 2 || (vi == 1 && show_v) { gutter } else { 0.0 };
            let inset_h = if hi == 2 || (hi == 1 && show_h) { gutter } else { 0.0 };
            let held = if acs != 0 && (inset_v > 0.0 || inset_h > 0.0) {
                let inset_sz = egui::vec2((rect.width() - inset_v).max(0.0), (rect.height() - inset_h).max(0.0));
                self.content_size_in(r, inset_sz, me.scale, acs, 0, inset_sz.x)
            } else {
                held
            };
            let auto_x = if acs & 1 != 0 { held.x + if inset_v > 0.0 { th } else { 0.0 } } else { 0.0 };
            let auto_y = if acs & 2 != 0 { held.y + if inset_h > 0.0 { th } else { 0.0 } } else { 0.0 };
            if acs & 1 != 0 {
                raw.x = raw.x.max(auto_x);
            }
            if acs & 2 != 0 {
                raw.y = raw.y.max(auto_y);
            }
            let floor = egui::vec2(
                (rect.width() - inset_v).max(0.0).max(auto_x),
                (rect.height() - inset_h).max(0.0).max(auto_y),
            );
            let canvas = raw.max(floor);
            let window = egui::vec2(
                (rect.width() - if show_v { gutter } else { 0.0 }).max(0.0),
                (rect.height() - if show_h { gutter } else { 0.0 }).max(0.0),
            );
            let max_scroll = (canvas - window).max(egui::Vec2::ZERO);
            let cp = vec2(d, r, "CanvasPosition", [0.0, 0.0]);
            let cp = [cp[0].clamp(0.0, max_scroll.x), cp[1].clamp(0.0, max_scroll.y)];
            let fit = crate::gui::CanvasFit {
                basis: [parent.width(), parent.height()],
                floor: [floor.x, floor.y],
                scale: me.scale,
            };
            if let Some(b) = self.gui.layout.get_mut(&r) {
                b.canvas = Some([canvas.x, canvas.y]);
                b.window = Some([window.x, window.y]);
                b.canvas_fit = Some(fit);
            }
            if let Some((_, b)) = self.boxes.iter_mut().rev().find(|(k, _)| *k == r) {
                b.canvas = Some([canvas.x, canvas.y]);
                b.window = Some([window.x, window.y]);
                b.canvas_fit = Some(fit);
            }
            let left_shift = if vpos == 1 {
                if inset_v > 0.0 { inset_v } else if show_v { gutter } else { 0.0 }
            } else {
                0.0
            };
            let origin = Pos2::new(
                rect.left() + left_shift - cp[0],
                rect.top() - cp[1],
            );
            let canvas_rect = Rect::from_min_size(origin, canvas);
            let mut inner_canvas = padded(d, r, canvas_rect, me.scale);
            if chat_style {
                inner_canvas = inner_canvas.shrink(17.0 * me.scale);
            }
            // On an AutomaticCanvasSize axis, children and layouts resolve Scale
            // against the ScrollingFrame's window/frame axis size rather than the
            // expanded canvas (matching Roblox's circular-dependency break).
            if acs & 1 != 0 {
                let auto_w = (rect.width() - inset_v).max(0.0);
                inner_canvas.max.x = inner_canvas.min.x + auto_w;
            }
            if acs & 2 != 0 {
                let auto_h = (rect.height() - inset_h).max(0.0);
                inner_canvas.max.y = inner_canvas.min.y + auto_h;
            }
            self.children(r, inner_canvas, child_me);
            let st = num(d, r, "ScrollBarImageTransparency", 0.0);
            let div_w = sf_border * me.scale;
            if div_w > 0.0 && bg_t < 1.0 {
                let bc = color(d, r, "BorderColor3", [0.106, 0.165, 0.208]);
                let bcol = rgba([bc[0] * child_me.tint[0], bc[1] * child_me.tint[1], bc[2] * child_me.tint[2]], (1.0 - bg_t) * child_me.alpha);
                if show_v && th > 0.0 {
                    let dx = if vpos == 1 { rect.left() + th } else { rect.right() - th - div_w };
                    let div = Rect::from_min_size(Pos2::new(dx, rect.top()), egui::vec2(div_w, rect.height()));
                    self.push(Shape::rect_filled(div, 0.0, bcol), &child_me);
                }
                if show_h && th > 0.0 {
                    let dy = rect.bottom() - th - div_w;
                    let div = Rect::from_min_size(Pos2::new(rect.left(), dy), egui::vec2(rect.width(), div_w));
                    self.push(Shape::rect_filled(div, 0.0, bcol), &child_me);
                }
            }
            if th > 0.0 && st < 1.0 {
                if show_v {
                    let bar_x = if vpos == 1 { rect.left() } else { rect.right() - th };
                    let track = Rect::from_min_size(Pos2::new(bar_x, rect.top()), egui::vec2(th, window.y));
                    self.scroll_bar(r, track, canvas.y, cp[1], th, st, &child_me, true);
                }
                if show_h {
                    let bar_x = rect.left() + if vpos == 1 && show_v { gutter } else { 0.0 };
                    let track = Rect::from_min_size(Pos2::new(bar_x, rect.bottom() - th), egui::vec2(window.x, th));
                    self.scroll_bar(r, track, canvas.x, cp[0], th, st, &child_me, false);
                }
            }
        } else {
            self.children(r, content, child_me);
        }
        if let Some((prev_len, prev_arc)) = rot_clip_restore {
            self.gui.rot_clips.truncate(prev_len);
            self.gui.rot_clips_arc = prev_arc;
        }
        if let Some((saved_items, saved_rec, reads_from, kids_from, saved_rot_clips, saved_rot_arc)) = cg_saved {
            let sub_items = std::mem::replace(&mut self.items, saved_items);
            self.rec = saved_rec;
            self.gui.rot_clips = saved_rot_clips;
            self.gui.rot_clips_arc = saved_rot_arc;
            let extra_reads: Vec<(Ref, Ref)> = self.gui.walk_reads[reads_from..]
                .iter()
                .map(|&(x, _)| (x, r))
                .chain(self.gui.walk_kids[kids_from..].iter().map(|&k| (k, r)))
                .collect();
            self.gui.walk_reads.extend(extra_reads);
            if !outer_me.aff.is_id() {
                for h in &mut self.hits[cg_hits_start..] {
                    if h.r != r {
                        h.aff = h.aff.then(&outer_me.aff);
                    }
                }
            }
            self.composite_canvas_group(r, rect, corner_arr, group_c, group_t, gradient, sub_items, &outer_me);
            let stroke_me = Down {
                alpha: outer_me.alpha * (1.0 - group_t),
                tint: [outer_me.tint[0] * group_c[0], outer_me.tint[1] * group_c[1], outer_me.tint[2] * group_c[2]],
                ..outer_me
            };
            for b in &border_strokes {
                self.border_stroke(b, rect, corner_arr, feather, &stroke_me);
            }
            if let Some((sel, is_core)) = self.selected_object() {
                if sel == r {
                    self.draw_selection_cursor(r, is_core, rect, corner, feather, &stroke_me);
                }
            }
        }
    }

    /// A ScrollingFrame's vertical or horizontal thumb as Studio draws it.
    #[allow(clippy::too_many_arguments)]
    fn scroll_bar(&mut self, r: Ref, track: Rect, canvas_len: f32, cp: f32, th: f32, st: f32, me: &Down, vertical: bool) {
        let d = self.input.doc;
        let view = if vertical { track.height() } else { track.width() };
        if view <= 0.0 || canvas_len <= view {
            return;
        }
        let len = (view * view / canvas_len).max(2.0 * th + 1.0).min(view);
        let travel = (canvas_len - view).max(1e-3);
        let off = (cp / travel).clamp(0.0, 1.0) * (view - len);
        let bar = if vertical {
            Rect::from_min_size(Pos2::new(track.left(), track.top() + off), egui::vec2(th, len))
        } else {
            Rect::from_min_size(Pos2::new(track.left() + off, track.top()), egui::vec2(len, th))
        };
        let ic = color(d, r, "ScrollBarImageColor3", [1.0, 1.0, 1.0]);
        let tint = me.tint;
        let c = rgba([ic[0] * tint[0], ic[1] * tint[1], ic[2] * tint[2]], (1.0 - st) * me.alpha);
        let image = |prop: &str, dflt: &str| {
            let has = has_eff_prop(d, r, prop);
            if has { text_prop(d, r, prop) } else { dflt.to_string() }
        };
        let cap = th.min(len * 0.5);
        let parts = if vertical {
            [
                (image("TopImage", "rbxasset://textures/ui/Scroll/scroll-top.png"), Rect::from_min_size(bar.min, egui::vec2(th, cap))),
                (
                    image("MidImage", "rbxasset://textures/ui/Scroll/scroll-middle.png"),
                    Rect::from_min_max(Pos2::new(bar.left(), bar.top() + cap), Pos2::new(bar.right(), bar.bottom() - cap)),
                ),
                (
                    image("BottomImage", "rbxasset://textures/ui/Scroll/scroll-bottom.png"),
                    Rect::from_min_max(Pos2::new(bar.left(), bar.bottom() - cap), bar.max),
                ),
            ]
        } else {
            [
                (image("TopImage", "rbxasset://textures/ui/Scroll/scroll-top.png"), Rect::from_min_size(bar.min, egui::vec2(cap, th))),
                (
                    image("MidImage", "rbxasset://textures/ui/Scroll/scroll-middle.png"),
                    Rect::from_min_max(Pos2::new(bar.left() + cap, bar.top()), Pos2::new(bar.right() - cap, bar.bottom())),
                ),
                (
                    image("BottomImage", "rbxasset://textures/ui/Scroll/scroll-bottom.png"),
                    Rect::from_min_max(Pos2::new(bar.right() - cap, bar.top()), bar.max),
                ),
            ]
        };
        if parts.iter().all(|(id, _)| id.is_empty()) {
            return;
        }
        let mut drew = false;
        for (id, dst) in parts {
            if id.is_empty() || dst.width() <= 0.0 || dst.height() <= 0.0 {
                continue;
            }
            let Some((tex, _)) = self.gui.texture(self.ctx, self.input.store, self.input.doc_dir, &id) else {
                continue;
            };
            drew = true;
            // Studio's scroll-top/bottom.png are vertical half-capsules; horizontal
            // scrollbars rotate them 90 deg CCW so texture top (v=0) is left and
            // texture bottom (v=1) is right.
            let mesh = if vertical {
                let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                quad_mesh(dst, full, tex, &|_| c, 1)
            } else {
                let mut m = Mesh::with_texture(tex);
                m.vertices.extend_from_slice(&[
                    Vertex { pos: dst.left_top(), uv: Pos2::new(1.0, 0.0), color: c },
                    Vertex { pos: dst.right_top(), uv: Pos2::new(1.0, 1.0), color: c },
                    Vertex { pos: dst.right_bottom(), uv: Pos2::new(0.0, 1.0), color: c },
                    Vertex { pos: dst.left_bottom(), uv: Pos2::new(0.0, 0.0), color: c },
                ]);
                m.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
                m
            };
            self.push(Shape::Mesh(mesh.into()), me);
        }
        if !drew {
            // No content folder: a plain bar.
            let pts = [bar.left_top(), bar.right_top(), bar.right_bottom(), bar.left_bottom()];
            self.push(Shape::Mesh(fill_mesh(&pts, &|_| c).into()), me);
        }
    }

    fn selected_object(&self) -> Option<(Ref, bool)> {
        if !super::share().selection_visible {
            return None;
        }
        let d = self.input.doc;
        let gs = d.find_child(d.dom.root_ref(), "GuiService")?;
        if let Some(Variant::Ref(r)) = d.prop(gs, "SelectedCoreObject") {
            if d.exists(r) {
                return Some((r, true));
            }
        }
        match d.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if d.exists(r) => Some((r, false)),
            _ => None,
        }
    }

    /// One Border UIStroke around `rect` (corner: per-corner UICorner radii).
    fn border_stroke(&mut self, b: &BorderStroke, rect: Rect, corner: [f32; 4], feather: f32, me: &Down) {
        let d = self.input.doc;
        let (inner, outer) = stroke_band_radii(rect, corner, b.th, b.shift, b.join, b.outside);
        let crisp = me.aff.is_id();
        let tint = me.tint;
        let col = [b.color[0] * tint[0], b.color[1] * tint[1], b.color[2] * tint[2]];
        let a = (1.0 - b.transparency) * me.alpha;
        let mesh = match child_of_class(d, b.stroke, "UIGradient") {
            Some(g) => {
                let gr = Grad::new(d, g, rect.expand(b.shift + b.th * 0.5));
                let f = |p: Pos2| {
                    let (c, t) = gr.at(p);
                    rgba([col[0] * c[0], col[1] * c[1], col[2] * c[2]], a * (1.0 - t))
                };
                gr.mesh(stroke_band_mesh(inner, outer, feather, crisp, Color32::WHITE), &f)
            }
            None => stroke_band_mesh(inner, outer, feather, crisp, rgba(col, a)),
        };
        self.push(Shape::Mesh(mesh.into()), me);
    }

    /// Draws the keyboard / gamepad selection cursor around `r`, honoring
    /// `GuiObject.SelectionImageObject`.
    fn draw_selection_cursor(
        &mut self,
        r: Ref,
        is_core: bool,
        rect: Rect,
        corner: Option<[f32; 4]>,
        feather: f32,
        me: &Down,
    ) {
        let d = self.input.doc;
        if let Some(Variant::Ref(img)) = d.prop(r, "SelectionImageObject") {
            if d.exists(img) {
                let stroke = child_of_class(d, img, "UIStroke")
                    .or_else(|| {
                        d.dom.get_by_ref(img)?.children().iter().copied().find_map(|c| {
                            if d.class_of(c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                                && boolp(d, c, "Visible", true)
                            {
                                child_of_class(d, c, "UIStroke")
                            } else {
                                None
                            }
                        })
                    })
                    .filter(|s| {
                        boolp(d, *s, "Enabled", true)
                            && num(d, *s, "Transparency", 0.0) < 1.0
                            && num(d, *s, "Thickness", 1.0) > 0.0
                    });
                if let Some(s) = stroke {
                    let th = num(d, s, "Thickness", 2.0) * me.scale;
                    let st = num(d, s, "Transparency", 0.0).clamp(0.0, 1.0);
                    let c = rgba(color(d, s, "Color", [1.0, 1.0, 1.0]), (1.0 - st) * me.alpha);
                    let expand = th;
                    let sel_rect = rect.expand(expand);
                    let sel_corner = corner.map(|rads| rads.map(|rad| if rad >= 0.5 { rad + expand } else { 0.0 }));
                    self.push(
                        Shape::Mesh(stroke_rounded_aa_mesh_radii(sel_rect, sel_corner, th, feather, &|_| c).into()),
                        me,
                    );
                    return;
                }
                let bg_vis = num(d, img, "BackgroundTransparency", 0.0) < 1.0;
                let img_vis = d
                    .class_of(img)
                    .is_some_and(|k| matches!(k.as_str(), "ImageLabel" | "ImageButton"))
                    && !text_prop(d, img, "Image").is_empty()
                    && num(d, img, "ImageTransparency", 0.0) < 1.0;
                let child_vis = d.dom.get_by_ref(img).is_some_and(|inst| {
                    inst.children().iter().any(|&c| {
                        d.class_of(c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                            && boolp(d, c, "Visible", true)
                    })
                });
                if !bg_vis && !img_vis && !child_vis {
                    return;
                }
            }
        }
        let (c, th, expand) = if is_core {
            (Color32::WHITE, 2.5 * me.scale, 2.5 * me.scale)
        } else {
            let [cr, cg, cb] = mech::GUI_SELECTION_RGB;
            (Color32::from_rgb(cr, cg, cb), 2.0, 2.0)
        };
        let sel_rect = rect.expand(expand);
        let sel_corner = corner.map(|rads| rads.map(|rad| if rad >= 0.5 { rad + expand } else { 0.0 }));
        self.push(
            Shape::Mesh(stroke_rounded_aa_mesh_radii(sel_rect, sel_corner, th, feather, &|_| c).into()),
            me,
        );
    }

    /// ImageLabel / ImageButton with HoverImage/PressedImage, ImageRect* (including
    /// negative flip), ResampleMode, ScaleType, UICorner, and UIGradient.
    #[allow(clippy::too_many_arguments)]
    fn image(
        &mut self,
        r: Ref,
        rect: Rect,
        me: &Down,
        gradient: Option<Ref>,
        corner: Option<[f32; 4]>,
        btn_hovered: bool,
        btn_pressed: bool,
    ) {
        let d = self.input.doc;
        let cls = d.class_of(r);
        let video = matches!(cls.as_deref(), Some("VideoFrame" | "VideoDisplay"));
        let id = if video {
            self.gui.no_cache = Some("video");
            crate::runtime::domains::media::video::surface_uri(r).unwrap_or_default()
        } else {
            let mut img_id = String::new();
            if cls.as_deref() == Some("ImageButton") {
                if btn_pressed {
                    img_id = text_prop(d, r, "PressedImage");
                }
                if img_id.is_empty() && btn_hovered {
                    img_id = text_prop(d, r, "HoverImage");
                }
            }
            if img_id.is_empty() {
                img_id = text_prop(d, r, "Image");
            }
            img_id
        };
        let it = num(d, r, if video { "VideoTransparency" } else { "ImageTransparency" }, 0.0);
        if id.is_empty() || it >= 1.0 {
            return;
        }
        let pixelated = !video && enum_u32(eff_prop(d, r, "ResampleMode")).unwrap_or(0) == 1;
        let tex_res = if pixelated {
            self.gui.texture_nearest(self.ctx, self.input.store, self.input.doc_dir, &id)
        } else {
            self.gui.texture(self.ctx, self.input.store, self.input.doc_dir, &id)
        };
        let Some((tex, [tw, th])) = tex_res else {
            return;
        };
        let ic = color(d, r, if video { "VideoColor3" } else { "ImageColor3" }, [1.0, 1.0, 1.0]);
        let (tw, th) = (tw as f32, th as f32);
        let off = vec2(d, r, if video { "VideoRectOffset" } else { "ImageRectOffset" }, [0.0, 0.0]);
        let sz = vec2(d, r, if video { "VideoRectSize" } else { "ImageRectSize" }, [0.0, 0.0]);
        // ImageRectSize supports negative axes for horizontal/vertical flipping;
        // clamp both endpoints into [0, tex_size] while preserving flip orientation.
        let (src_min, src_max) = if sz[0] != 0.0 || sz[1] != 0.0 {
            let x0 = off[0].clamp(0.0, tw);
            let y0 = off[1].clamp(0.0, th);
            let x1 = if sz[0] != 0.0 { (off[0] + sz[0]).clamp(0.0, tw) } else { tw };
            let y1 = if sz[1] != 0.0 { (off[1] + sz[1]).clamp(0.0, th) } else { th };
            (Pos2::new(x0, y0), Pos2::new(x1, y1))
        } else {
            (Pos2::ZERO, Pos2::new(tw, th))
        };
        let src_w = src_max.x - src_min.x;
        let src_h = src_max.y - src_min.y;
        if src_w.abs() < 1e-4 || src_h.abs() < 1e-4 {
            return;
        }
        let src_uv = Rect::from_min_max(
            Pos2::new(src_min.x / tw, src_min.y / th),
            Pos2::new(src_max.x / tw, src_max.y / th),
        );
        let uv_of = |x0: f32, y0: f32, x1: f32, y1: f32| {
            Rect::from_min_max(Pos2::new(x0 / tw, y0 / th), Pos2::new(x1 / tw, y1 / th))
        };
        let alpha = (1.0 - it) * me.alpha;
        let tint = me.tint;
        let grad = gradient.map(|g| Grad::new(d, g, rect));
        let paint = |p: Pos2| match &grad {
            Some(g) => {
                let (c, t) = g.at(p);
                rgba(
                    [
                        ic[0] * c[0] * tint[0],
                        ic[1] * c[1] * tint[1],
                        ic[2] * c[2] * tint[2],
                    ],
                    alpha * (1.0 - t),
                )
            }
            None => rgba([ic[0] * tint[0], ic[1] * tint[1], ic[2] * tint[2]], alpha),
        };
        let col = |p: Pos2| if grad.is_some() { Color32::WHITE } else { paint(p) };
        let mut meshes: Vec<Mesh> = Vec::new();
        // ScaleType: Stretch 0, Slice 1, Tile 2, Fit 3, Crop 4.
        let scale_type = enum_u32(eff_prop(d, r, "ScaleType")).unwrap_or(0);
        // Minified Stretch / Fit / Crop images sample a mip copy (skipped for Pixelated).
        let tex = if !pixelated && matches!(scale_type, 0 | 3 | 4) && rect.width() > 0.0 && rect.height() > 0.0 {
            let ppp = self.ctx.pixels_per_point();
            let m = (src_w.abs() / (rect.width() * ppp)).min(src_h.abs() / (rect.height() * ppp));
            self.gui.mip(&id, tex, m)
        } else {
            tex
        };
        let corner_arr = corner.unwrap_or([0.0; 4]);
        let has_corner = corner_arr.iter().any(|&rad| rad >= 0.5);
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        let quad = |dst: Rect, uv: Rect| {
            if has_corner {
                rounded_quad_mesh_radii(dst, uv, tex, &col, corner_arr, feather)
            } else {
                quad_mesh(dst, uv, tex, &col, 1)
            }
        };
        match scale_type {
            1 => {
                let abs_w = src_w.abs();
                let abs_h = src_h.abs();
                let sc = match eff_prop(d, r, "SliceCenter") {
                    Some(Variant::Rect(rc)) => Rect::from_min_max(
                        Pos2::new(rc.min.x, rc.min.y),
                        Pos2::new(rc.max.x, rc.max.y),
                    ),
                    _ => Rect::from_min_size(Pos2::ZERO, egui::vec2(abs_w, abs_h)),
                };
                let k = num(d, r, "SliceScale", 1.0) * me.scale;
                let fx = |v: f32| src_min.x + v * src_w.signum();
                let fy = |v: f32| src_min.y + v * src_h.signum();
                let xs = [fx(0.0), fx(sc.left()), fx(sc.right()), fx(abs_w)];
                let ys = [fy(0.0), fy(sc.top()), fy(sc.bottom()), fy(abs_h)];
                let fit = |a: f32, b: f32, room: f32| {
                    let (a, b) = (a.max(0.0), b.max(0.0));
                    let f = if a + b > room && a + b > 0.0 { room.max(0.0) / (a + b) } else { 1.0 };
                    (a * f, b * f)
                };
                let (dl, dr) = fit(sc.left() * k, (abs_w - sc.right()) * k, rect.width());
                let (dt, db) = fit(sc.top() * k, (abs_h - sc.bottom()) * k, rect.height());
                let dx = [rect.left(), rect.left() + dl, rect.right() - dr, rect.right()];
                let dy = [rect.top(), rect.top() + dt, rect.bottom() - db, rect.bottom()];
                for j in 0..3 {
                    for i in 0..3 {
                        let dst = Rect::from_min_max(Pos2::new(dx[i], dy[j]), Pos2::new(dx[i + 1], dy[j + 1]));
                        if dst.width() > 0.0 && dst.height() > 0.0 {
                            let mut m = quad_mesh(dst, uv_of(xs[i], ys[j], xs[i + 1], ys[j + 1]), tex, &col, 1);
                            if has_corner {
                                m = clip_mesh_rounded(m, rect, corner_arr);
                            }
                            if !m.indices.is_empty() {
                                meshes.push(m);
                            }
                        }
                    }
                }
            }
            2 => {
                let ts = udim2(d, r, "TileSize");
                let mut tsz = egui::vec2(
                    (ts[0] * rect.width() + ts[1] * me.scale).max(1.0),
                    (ts[2] * rect.height() + ts[3] * me.scale).max(1.0),
                );
                let mut nx = (rect.width() / tsz.x).ceil().max(1.0) as usize;
                let mut ny = (rect.height() / tsz.y).ceil().max(1.0) as usize;
                if nx.saturating_mul(ny) > 4096 {
                    let scale_up = ((nx as f32 * ny as f32) / 4096.0).sqrt();
                    tsz *= scale_up;
                    nx = (rect.width() / tsz.x).ceil().max(1.0) as usize;
                    ny = (rect.height() / tsz.y).ceil().max(1.0) as usize;
                }
                for j in 0..ny {
                    for i in 0..nx {
                        let dst = Rect::from_min_size(
                            Pos2::new(rect.left() + i as f32 * tsz.x, rect.top() + j as f32 * tsz.y),
                            tsz,
                        );
                        let vis = dst.intersect(rect);
                        if vis.width() <= 0.0 || vis.height() <= 0.0 {
                            continue;
                        }
                        let u0 = src_min.x + (vis.left() - dst.left()) / tsz.x * src_w;
                        let v0 = src_min.y + (vis.top() - dst.top()) / tsz.y * src_h;
                        let u1 = src_min.x + (vis.right() - dst.left()) / tsz.x * src_w;
                        let v1 = src_min.y + (vis.bottom() - dst.top()) / tsz.y * src_h;
                        let mut m = quad_mesh(vis, uv_of(u0, v0, u1, v1), tex, &col, 1);
                        if has_corner {
                            m = clip_mesh_rounded(m, rect, corner_arr);
                        }
                        if !m.indices.is_empty() {
                            meshes.push(m);
                        }
                    }
                }
            }
            3 => {
                let k = (rect.width() / src_w.abs()).min(rect.height() / src_h.abs());
                let dst = Rect::from_center_size(rect.center(), egui::vec2(src_w.abs(), src_h.abs()) * k);
                meshes.push(quad(dst, src_uv));
            }
            4 => {
                let k = (rect.width() / src_w.abs()).max(rect.height() / src_h.abs());
                let shown_w = (rect.width() / k) * src_w.signum();
                let shown_h = (rect.height() / k) * src_h.signum();
                let cx = (src_min.x + src_max.x) * 0.5;
                let cy = (src_min.y + src_max.y) * 0.5;
                meshes.push(quad(
                    rect,
                    uv_of(cx - shown_w * 0.5, cy - shown_h * 0.5, cx + shown_w * 0.5, cy + shown_h * 0.5),
                ));
            }
            _ => meshes.push(quad(rect, src_uv)),
        }
        for m in meshes {
            let m = match &grad {
                Some(g) => g.mesh(m, &paint),
                None => m,
            };
            self.push(Shape::Mesh(m.into()), me);
        }
    }

    /// Text with its font, size (TextScaled, UITextSizeConstraint), wrapping,
    /// truncation, alignment, rich text and outline. Returns `(TextBounds, TextFits)`.
    fn text(
        &mut self,
        r: Ref,
        class: &str,
        rect: Rect,
        me: &Down,
        ui_stroke: Option<Ref>,
        fill_grad: Option<Grad>,
        box_rect: Rect,
    ) -> (Option<[f32; 2]>, bool) {
        let d = self.input.doc;
        let _text = rustudio_core::bench::scope("gui_text");
        let raw_text = text_prop(d, r, "Text");
        let text_col = color(d, r, "TextColor3", [0.0, 0.0, 0.0]);
        let mut col = text_col;
        let tt = num(d, r, "TextTransparency", 0.0);
        let focused = self.gui.focus == Some(r);
        let is_textbox = class == "TextBox";
        let has_preedit = focused && !self.gui.ime_preedit.is_empty();
        let is_placeholder = is_textbox && raw_text.is_empty() && !has_preedit;
        // Roblox shows PlaceholderText whenever Text is empty, even while focused.
        let mut text = if is_placeholder {
            col = color(d, r, "PlaceholderColor3", [0.5, 0.5, 0.5]);
            text_prop(d, r, "PlaceholderText")
        } else if has_preedit {
            let cur_b = {
                let sh = super::share();
                let c = sh.tb_cursor.get(&r).copied().unwrap_or(self.gui.tb_cursor);
                if c < 1 { raw_text.len() } else { textbox::clamp_byte_pos(&raw_text, (c - 1) as usize) }
            };
            let mut composed = String::with_capacity(raw_text.len() + self.gui.ime_preedit.len());
            composed.push_str(&raw_text[..cur_b]);
            composed.push_str(&self.gui.ime_preedit);
            composed.push_str(&raw_text[cur_b..]);
            composed
        } else {
            raw_text.clone()
        };
        if !is_textbox || is_placeholder {
            if let Some(loc) = crate::runtime::domains::players_chat::loc::auto_localize(d, r, &text) {
                text = loc;
            }
        }
        let max_vis = num(d, r, "MaxVisibleGraphemes", -1.0) as i32;
        let font = font_of(d, r);
        let family = self.gui.family(self.ctx, self.input.store, &font);
        // Disable RichText while a TextBox is actively focused for editing.
        let rich = boolp(d, r, "RichText", false) && !(is_textbox && focused);
        let wrapped = boolp(d, r, "TextWrapped", false);
        let scaled = boolp(d, r, "TextScaled", false);
        let line_height = num(d, r, "LineHeight", 1.0);
        let tsc = child_of_class(d, r, "UITextSizeConstraint");
        // TextTruncate: None 0, AtEnd 1, SplitWord 2.
        let trunc_mode = enum_u32(eff_prop(d, r, "TextTruncate")).unwrap_or(0);
        let truncate = trunc_mode != 0;
        // TextXAlignment: Left 0, Right 1, Center 2. TextYAlignment: Top 0, Center 1, Bottom 2.
        let xa = enum_u32(eff_prop(d, r, "TextXAlignment")).unwrap_or(2);
        let ya = enum_u32(eff_prop(d, r, "TextYAlignment")).unwrap_or(1);
        let tint = me.tint;
        let alpha = me.alpha;
        let ui_scale = me.scale;
        let em_per_size = self.em_per_size(&family);
        note_text_face(self.ctx, &font, &family, em_per_size);
        let mut runs = if rich {
            let mut rlist = rich_runs(&text);
            if !is_placeholder && max_vis >= 0 {
                rlist = truncate_runs_graphemes(rlist, max_vis);
            }
            rlist
        } else {
            if !is_placeholder && max_vis >= 0 {
                text = textbox::limit_visible_graphemes(&text, max_vis).to_string();
            }
            vec![Run {
                text: apply_font_ligatures(&family, &text).into_owned(),
                italic: font.2,
                ..Default::default()
            }]
        };
        // Resolve per-run egui font family + em ratio (supports <font face/family/weight>, <b>, <i>).
        let base_is_italic_file = matches!(&family, FontFamily::Name(n) if n.contains("Italic") || n.contains("Oblique"));
        let mut run_fonts: Vec<(FontFamily, f32, bool, bool)> = Vec::with_capacity(runs.len());
        for run in &mut runs {
            if rich {
                let rf = resolve_run_font(&font, run);
                let (fam, em, real_it, has_b) = if rf == font {
                    (family.clone(), em_per_size, base_is_italic_file, font.1 >= 600)
                } else {
                    let fam = self.gui.family(self.ctx, self.input.store, &rf);
                    let em = self.em_per_size(&fam);
                    note_text_face(self.ctx, &rf, &fam, em);
                    let r_it = matches!(&fam, FontFamily::Name(n) if n.contains("Italic") || n.contains("Oblique"))
                        || (rf.2 && fam != family);
                    let h_b = rf.1 >= 600 && (font.1 >= 600 || fam != family);
                    (fam, em, r_it, h_b)
                };
                if let Cow::Owned(s) = apply_font_ligatures(&fam, &run.text) {
                    run.text = s;
                }
                run_fonts.push((fam, em, real_it, has_b));
            } else {
                run_fonts.push((family.clone(), em_per_size, base_is_italic_file, font.1 >= 600));
            }
        }
        let legacy_scale = legacy_text_scale(&font);
        let build = |size: f32, wrap: bool| -> LayoutJob {
            let mut job = LayoutJob::default();
            for (run, (fam, em, real_italic, has_bold)) in runs.iter().zip(&run_fonts) {
                let mut rs = run.size.map(|s| s * ui_scale * legacy_scale).unwrap_or(size);
                if run.smallcaps {
                    rs *= 0.78;
                }
                let rs = safe_font_size(rs);
                let c = run.color.unwrap_or(col);
                let color = rgba(
                    [c[0] * tint[0], c[1] * tint[1], c[2] * tint[2]],
                    (1.0 - run.transparency.unwrap_or(tt)) * alpha,
                );
                let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * *em), fam.clone()), color);
                f.studio_text_size = Some(rs);
                f.line_height = Some(rs * line_height);
                f.italics = run.italic && !*real_italic;
                if run.underline {
                    f.underline = Stroke::new((rs / 14.0).max(1.0), color);
                }
                if run.strike {
                    f.strikethrough = Stroke::new((rs / 14.0).max(1.0), color);
                }
                if let Some(mc) = run.mark_color {
                    let mtr = run.mark_transparency.unwrap_or(0.0).clamp(0.0, 1.0);
                    f.background = rgba(
                        [mc[0] * tint[0], mc[1] * tint[1], mc[2] * tint[2]],
                        (1.0 - mtr) * alpha,
                    );
                }
                if (run.bold || run.weight.is_some_and(|w| w >= 600)) && !*has_bold {
                    f.extra_letter_spacing = rs * 0.04;
                }
                job.append(&run.text, 0.0, f);
            }
            job.wrap.max_width = if wrap || truncate {
                rect.width().max(1.0) + if truncate && !wrap { 0.5 } else { 0.0 }
            } else {
                f32::INFINITY
            };
            if truncate {
                if !wrap {
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = trunc_mode == 2;
                } else {
                    let row_step = (size * line_height).max(1.0);
                    let max_rows = ((rect.height() + size * (line_height - 1.0) + 0.5) / row_step)
                        .floor()
                        .max(1.0) as usize;
                    job.wrap.max_rows = max_rows;
                    job.wrap.break_anywhere = trunc_mode == 2;
                }
                job.wrap.overflow_character = Some('…');
            }
            job.halign = match xa {
                0 => egui::Align::LEFT,
                1 => egui::Align::RIGHT,
                _ => egui::Align::Center,
            };
            job.keep_trailing_whitespace = true;
            job.round_output_to_gui = false;
            job
        };
        let ctx = self.ctx;
        let mut size = num(d, r, "TextSize", 14.0) * me.scale * legacy_text_scale(&font);
        if !scaled {
            if let Some(c) = tsc {
                size = constrain_font_size(
                    size,
                    num(d, c, "MinTextSize", 1.0) * me.scale,
                    num(d, c, "MaxTextSize", 100.0) * me.scale,
                );
            }
        }
        size = safe_font_size(size);
        let empty_runs = runs.iter().all(|run| run.text.is_empty());
        if empty_runs && !focused {
            return (Some([0.0, size]), size <= rect.height() + 0.5);
        }
        let has_custom_size = rich && runs.iter().any(|r| r.size.is_some());
        let simple = !rich && !truncate && single_line_ascii(&text);
        let mut fitted = Some(size);
        if scaled {
            let max = (tsc
                .map(|c| num(d, c, "MaxTextSize", 100.0))
                .unwrap_or(100.0)
                .min(100.0)
                * me.scale.max(1.0))
                .max(1.0);
            #[cfg(target_arch = "wasm32")]
            let max = if rustudio_core::rustudio_settings::mobile_ui() {
                max.min(64.0)
            } else {
                max
            };
            fitted = self.gui.text_fit.size(ctx, rect.size(), max, simple, line_height, has_custom_size, &build);
            if let Some(fitted) = fitted {
                size = fitted;
                if let Some(c) = tsc {
                    size = size.max(num(d, c, "MinTextSize", 1.0) * me.scale);
                }
                #[cfg(target_arch = "wasm32")]
                if rustudio_core::rustudio_settings::mobile_ui() {
                    size = if self.screen.is_none() {
                        if size > 32.0 {
                            (size * 0.25).floor() * 4.0
                        } else if size > 16.0 {
                            (size * 0.5).floor() * 2.0
                        } else {
                            size.floor()
                        }
                    } else if size > 24.0 {
                        (size * 0.5).floor() * 2.0
                    } else {
                        size.floor()
                    };
                }
            }
        }
        size = safe_font_size(size);
        let galley = if fitted.is_none() {
            None
        } else {
            let _p = rustudio_core::bench::scope("gui_text_layout");
            if scaled && simple {
                self.gui.text_fit.layout(ctx, build(size, false)).and_then(|single| {
                    if single.size().x + 1.0 <= rect.width().max(1.0) {
                        Some(single)
                    } else {
                        self.gui.text_fit.layout(ctx, build(size, true))
                    }
                })
            } else {
                self.gui.text_fit.layout(ctx, build(size, wrapped || scaled))
            }
        };
        if galley.is_none() {
            self.gui.no_cache = Some("text deferred");
        }
        let Some(galley) = self.gui.text_fit.drawn(ctx, r, galley) else {
            return (None, false);
        };
        let gs = galley.size();
        let vis_h = if has_custom_size && (line_height - 1.0).abs() < 1e-4 {
            gs.y
        } else {
            text_rows_height(galley.rows.len(), size, line_height)
        };
        let x = match xa {
            0 => rect.left(),
            1 => rect.right(),
            _ => rect.center().x,
        };
        let y = match ya {
            0 => rect.top(),
            2 => rect.bottom() - vis_h,
            _ => rect.center().y - vis_h * 0.5,
        };
        let (tb_cur, tb_sel) = if focused {
            let sh = super::share();
            let c = sh.tb_cursor.get(&r).copied().unwrap_or(self.gui.tb_cursor);
            let s = sh.tb_sel.get(&r).copied().unwrap_or(self.gui.tb_sel);
            (c, s)
        } else {
            (-1, -1)
        };
        let char_idx_for_byte = |b: i32| -> usize {
            if b < 1 || is_placeholder {
                return 0;
            }
            let clamped = textbox::clamp_byte_pos(&text, (b - 1) as usize);
            text[..clamped].chars().count()
        };
        let caret_local_rect = if focused {
            if is_placeholder || text.is_empty() {
                let cx = 0.0;
                Rect::from_min_max(Pos2::new(cx, 0.0), Pos2::new(cx, size * line_height))
            } else {
                let cc = egui::text::CCursor::new(char_idx_for_byte(tb_cur));
                galley.pos_from_cursor(cc)
            }
        } else {
            Rect::NOTHING
        };
        let mut scroll_x = 0.0f32;
        let mut scroll_y = 0.0f32;
        let mut text_down = *me;
        if (is_textbox || focused) && !wrapped && !scaled && rect.width() > 0.0 {
            let view_w = rect.width();
            let content_w = galley.rect.width();
            if focused && !is_placeholder && content_w > view_w {
                let mut sx = self.gui.tb_scroll.get(&r).copied().unwrap_or(0.0);
                let caret_rel_x = (x + caret_local_rect.min.x) - rect.left();
                let margin = 2.0f32.min(view_w * 0.25);
                if caret_rel_x - sx > view_w - margin {
                    sx = caret_rel_x - (view_w - margin);
                } else if caret_rel_x - sx < 0.0 {
                    sx = caret_rel_x;
                }
                let max_scroll = ((x + galley.rect.right()) - rect.left() - (view_w - margin)).max(0.0);
                sx = sx.clamp(0.0, max_scroll);
                self.gui.tb_scroll.insert(r, sx);
                scroll_x = sx;
            } else {
                self.gui.tb_scroll.remove(&r);
            }
            if me.aff.is_id() && (focused || scroll_x > 0.0 || content_w > view_w || boolp(d, r, "ClipsDescendants", false)) {
                text_down.clip = me.clip.intersect(rect);
            }
        }
        let multi_line = boolp(d, r, "MultiLine", false);
        if (is_textbox || focused) && (multi_line || wrapped) && !scaled && rect.height() > 0.0 {
            let view_h = rect.height();
            let content_h = vis_h.max(galley.rect.height());
            if focused && !is_placeholder && content_h > view_h {
                let mut sy = self.gui.tb_scroll_y.get(&r).copied().unwrap_or(0.0);
                let caret_top = (y + caret_local_rect.min.y) - rect.top();
                let caret_bot = (y + caret_local_rect.max.y) - rect.top();
                if caret_bot - sy > view_h {
                    sy = caret_bot - view_h;
                } else if caret_top - sy < 0.0 {
                    sy = caret_top;
                }
                let max_sy = (content_h - view_h).max(0.0);
                sy = sy.clamp(0.0, max_sy);
                self.gui.tb_scroll_y.insert(r, sy);
                scroll_y = sy;
            } else {
                self.gui.tb_scroll_y.remove(&r);
            }
            if me.aff.is_id() && (focused || scroll_y > 0.0 || content_h > view_h || boolp(d, r, "ClipsDescendants", false)) {
                text_down.clip = me.clip.intersect(rect);
            }
        }
        let pos = Pos2::new(x - scroll_x, y - scroll_y);
        if is_textbox || focused {
            self.gui.tb_layouts.insert(
                r,
                TextBoxLayout {
                    galley: galley.clone(),
                    text_origin: pos,
                    screen_origin: self.screen,
                    aff: me.aff,
                    is_placeholder,
                    text: raw_text.clone(),
                },
            );
        }
        // Selection highlight (drawn BEHIND text, Roblox cornflower blue rgb(107, 161, 249)).
        if focused && !is_placeholder && tb_sel >= 1 && tb_cur >= 1 && tb_sel != tb_cur {
            let lo_b = textbox::clamp_byte_pos(&text, (tb_cur.min(tb_sel) - 1) as usize);
            let hi_b = textbox::clamp_byte_pos(&text, (tb_cur.max(tb_sel) - 1) as usize);
            if lo_b < hi_b {
                let lo_c = text[..lo_b].chars().count();
                let hi_c = text[..hi_b].chars().count();
                let lc_lo = galley.layout_from_cursor(egui::text::CCursor::new(lo_c));
                let lc_hi = galley.layout_from_cursor(egui::text::CCursor::new(hi_c));
                let sel_col = Color32::from_rgba_unmultiplied(
                    107,
                    161,
                    249,
                    (255.0 * me.alpha).round().clamp(0.0, 255.0) as u8,
                );
                for row_idx in lc_lo.row..=lc_hi.row.min(galley.rows.len().saturating_sub(1)) {
                    let row = &galley.rows[row_idx];
                    let x0 = if row_idx == lc_lo.row {
                        row.pos.x + row.x_offset(lc_lo.column)
                    } else {
                        row.rect().left()
                    };
                    let x1 = if row_idx == lc_hi.row {
                        row.pos.x + row.x_offset(lc_hi.column)
                    } else {
                        row.rect().right().max(row.rect().left() + size * 0.35)
                    };
                    if x1 > x0 {
                        let srect = Rect::from_min_max(
                            Pos2::new(pos.x + x0, pos.y + row.min_y()),
                            Pos2::new(pos.x + x1, pos.y + row.max_y()),
                        );
                        self.push(Shape::rect_filled(srect, 0.0, sel_col), &text_down);
                    }
                }
            }
        }
        // UIShadow with Mode = Text (1): drawn behind text strokes and fill.
        self.text_shadows(r, box_rect, pos, &galley, &text_down);
        // Contextual UIStroke, RichText <stroke>, or legacy TextStrokeTransparency.
        let ui = ui_stroke.and_then(|s| {
            let st = num(d, s, "Transparency", 0.0);
            let th = num(d, s, "Thickness", 1.0)
                * if enum_u32(eff_prop(d, s, "StrokeSizingMode")).unwrap_or(0) == 1 { size.min(100.0) } else { me.scale };
            (th > 0.0 && st < 1.0).then_some((s, th, st))
        });
        let has_rich_stroke = rich
            && runs.iter().any(|run| {
                run.stroke_color.is_some()
                    || run.stroke_thickness.is_some_and(|t| t > 0.0)
                    || run.stroke_joins.is_some()
            });
        if ui.is_some() || has_rich_stroke {
            let (base_sc, base_th, base_st, base_join, stroke_grad) = if let Some((s, th, st)) = ui {
                let j = match StrokeJoin::from_enum(enum_u32(eff_prop(d, s, "LineJoinMode")).unwrap_or(0)) {
                    StrokeJoin::Round => OutlineJoin::Round,
                    StrokeJoin::Bevel => OutlineJoin::Bevel,
                    StrokeJoin::Miter => OutlineJoin::Miter,
                };
                let sc = color(d, s, "Color", [0.0, 0.0, 0.0]);
                (sc, th, st, j, child_of_class(d, s, "UIGradient"))
            } else {
                ([0.0, 0.0, 0.0], 0.0, 1.0, OutlineJoin::Round, None)
            };
            let mut job = LayoutJob::default();
            job.wrap = galley.job.wrap.clone();
            job.halign = galley.job.halign;
            job.keep_trailing_whitespace = galley.job.keep_trailing_whitespace;
            job.round_output_to_gui = galley.job.round_output_to_gui;
            for (run, (fam, em, real_italic, has_bold)) in runs.iter().zip(&run_fonts) {
                let mut rs = run.size.map(|s| s * ui_scale * legacy_scale).unwrap_or(size);
                if run.smallcaps {
                    rs *= 0.78;
                }
                let rs = safe_font_size(rs);
                let r_sc = run.stroke_color.unwrap_or(base_sc);
                let r_sc = [r_sc[0] * tint[0], r_sc[1] * tint[1], r_sc[2] * tint[2]];
                let has_tag = run.stroke_color.is_some()
                    || run.stroke_thickness.is_some()
                    || run.stroke_joins.is_some();
                let r_th = run
                    .stroke_thickness
                    .map(|t| t * me.scale)
                    .unwrap_or(if has_tag { 1.0 * me.scale } else { base_th });
                let r_join = run
                    .stroke_joins
                    .map(|j| match StrokeJoin::from_enum(j) {
                        StrokeJoin::Round => OutlineJoin::Round,
                        StrokeJoin::Bevel => OutlineJoin::Bevel,
                        StrokeJoin::Miter => OutlineJoin::Miter,
                    })
                    .unwrap_or(base_join);
                let a = if run.transparency.is_some_and(|t| t >= 1.0) {
                    0.0
                } else {
                    let st = run.stroke_transparency.unwrap_or(if has_tag { 0.0 } else { base_st });
                    (1.0 - st).clamp(0.0, 1.0)
                };
                let (color, outline) = if r_th > 0.0 && a > 0.0 {
                    (rgba(r_sc, a * alpha), Some(GlyphOutline { radius: r_th, join: r_join }))
                } else {
                    (Color32::TRANSPARENT, None)
                };
                let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * *em), fam.clone()), color);
                f.studio_text_size = Some(rs);
                f.line_height = Some(rs * line_height);
                f.italics = run.italic && !*real_italic;
                f.outline = outline;
                if (run.bold || run.weight.is_some_and(|w| w >= 600)) && !*has_bold {
                    f.extra_letter_spacing = rs * 0.04;
                }
                job.append(&run.text, 0.0, f);
            }
            match self.gui.text_fit.layout(ctx, job) {
                Some(ring) => {
                    let ring = match stroke_grad {
                        Some(g) => {
                            let gl = Grad::new(d, g, box_rect);
                            recolor_galley_grad(&ring, pos, &gl)
                        }
                        None => ring,
                    };
                    self.push(Shape::Text(TextShape::new(pos, ring, Color32::TRANSPARENT)), &text_down);
                }
                None => self.gui.no_cache = Some("text deferred"),
            }
        } else if tt < 1.0 && num(d, r, "TextStrokeTransparency", 1.0) < 1.0 {
            let stroke_t = num(d, r, "TextStrokeTransparency", 1.0);
            let sc = color(d, r, "TextStrokeColor3", [0.0, 0.0, 0.0]);
            // Legacy TextStroke renders 4 diagonal 1px passes behind the text
            // and scales with TextTransparency (hidden when TextTransparency >= 1).
            let c = rgba(
                [sc[0] * tint[0], sc[1] * tint[1], sc[2] * tint[2]],
                (1.0 - stroke_t).clamp(0.0, 1.0) * (1.0 - tt).clamp(0.0, 1.0) * me.alpha,
            );
            let skip_transparent = rich
                && runs
                    .iter()
                    .any(|r| r.transparency.is_some_and(|t| t >= 1.0) || r.stroke_transparency.is_some_and(|t| t >= 1.0));
            let has_color_glyphs = galley
                .rows
                .iter()
                .any(|pr| !pr.row.visuals.color_glyph_vertex_starts.is_empty());
            let tinted = if skip_transparent || has_color_glyphs {
                Some(recolor_galley(&galley, pos, Some(Color32::TRANSPARENT), |_, orig| {
                    if skip_transparent && orig.a() == 0 { Color32::TRANSPARENT } else { c }
                }))
            } else {
                None
            };
            const OFFSETS: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
            for (dx, dy) in OFFSETS {
                let at = pos + egui::vec2(dx, dy);
                let ts = match &tinted {
                    Some(g) => TextShape::new(at, g.clone(), c),
                    None => {
                        let mut ts = TextShape::new(at, galley.clone(), c);
                        ts.override_text_color = Some(c);
                        ts
                    }
                };
                self.push(Shape::Text(ts), &text_down);
            }
        }
        let fill = match &fill_grad {
            Some(gl) => recolor_galley_grad(&galley, pos, gl),
            None => galley.clone(),
        };
        self.push(Shape::Text(TextShape::new(pos, fill, rgba(col, (1.0 - tt) * me.alpha))), &text_down);
        // Blinking caret in the focused TextBox (1 physical pixel wide, TextColor3,
        // solid for 0.53s after any input so it stays visible while moving/typing).
        if focused {
            self.gui.no_cache = Some("focused textbox");
            let now_s = ui_time(self.ctx);
            let elapsed = (now_s - self.gui.tb_blink).max(0.0);
            let blink_on = ((elapsed / 0.53) as u64) % 2 == 0;
            if blink_on {
                let ppp = self.ctx.pixels_per_point().max(1.0);
                let caret_w = 1.0 / ppp;
                let cx = ((pos.x + caret_local_rect.min.x) * ppp).round() / ppp;
                let (cy0, cy1) = if caret_local_rect.height() > 1.0 {
                    (pos.y + caret_local_rect.min.y, pos.y + caret_local_rect.max.y)
                } else {
                    (pos.y, pos.y + size * line_height)
                };
                let caret_rect = Rect::from_min_max(Pos2::new(cx, cy0), Pos2::new(cx + caret_w, cy1));
                self.push(
                    Shape::rect_filled(caret_rect, 0.0, rgba(text_col, (1.0 - tt) * me.alpha)),
                    &text_down,
                );
            }
        }
        let full_w = galley.rect.width().ceil();
        let has_custom_size = rich && runs.iter().any(|r| r.size.is_some());
        let full_h = if has_custom_size && (line_height - 1.0).abs() < 1e-4 {
            galley.rect.height().ceil()
        } else {
            text_rows_height(galley.rows.len(), size, line_height)
        };
        let fits = full_w <= rect.width() + 0.5 && full_h <= rect.height() + 0.5;
        let (tb_w, tb_h) = if wrapped && !scaled && galley.rows.len() > 1 && full_h > rect.height() + 0.5 {
            // Studio's TextBounds on overflowing wrapped text measures only the
            // rows that fit vertically inside the box while TextFits is false.
            let mut fit_rows = 0usize;
            for k in 1..=galley.rows.len() {
                if text_rows_height(k, size, line_height) <= rect.height() + 0.5 {
                    fit_rows = k;
                } else {
                    break;
                }
            }
            if fit_rows > 0 {
                let vis_w = galley.rows[..fit_rows]
                    .iter()
                    .map(|pr| pr.rect().width())
                    .fold(0.0f32, f32::max)
                    .ceil();
                (vis_w, text_rows_height(fit_rows, size, line_height))
            } else {
                (full_w, full_h)
            }
        } else {
            (full_w, full_h)
        };
        (Some([tb_w, tb_h]), fits)
    }

    /// A ViewportFrame: the renderer draws its parts (vf_render.rs, through
    /// the world's own scene and part shader) into a texture, composited
    /// here as one image tinted by ImageColor3 / ImageTransparency. The
    /// walk only records the render size; the camera and lighting are read
    /// each frame (`Gui::vf_requests`), so a moving camera or part doesn't
    /// walk the GUI again.
    ///
    /// Studio 0.747 (checks/viewport-frame-render/studio): the background is
    /// part of the image (the parts replace it; BackgroundTransparency is
    /// its alpha), ImageColor3 tints and ImageTransparency fades the whole
    /// image; a ViewportFrame in a SurfaceGui / BillboardGui under
    /// Workspace draws nothing at all (one in PlayerGui / StarterGui with
    /// an Adornee does).
    fn viewport_frame(
        &mut self,
        r: Ref,
        rect: Rect,
        me: &Down,
        corner: Option<[f32; 4]>,
        gradient: Option<Ref>,
    ) {
        let d = self.input.doc;
        if d.workspace().is_some_and(|w| d.is_ancestor(w, r)) {
            return;
        }
        let it = num(d, r, "ImageTransparency", 0.0);
        let ic = color(d, r, "ImageColor3", [1.0, 1.0, 1.0]);
        let corner_arr = corner.unwrap_or([0.0; 4]);
        let has_corner = corner_arr.iter().any(|&rad| rad >= 0.5);
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        let grad = gradient.map(|g| Grad::new(d, g, rect));
        // Every frame renders, from its camera or else its own CameraCFrame
        // (gui.rs `vf_camera`); one holding nothing is its background alone,
        // drawn here without a render target.
        if d.dom.get_by_ref(r).is_none_or(|i| i.children().is_empty()) {
            let bt = num(d, r, "BackgroundTransparency", 0.0);
            let bg = color(d, r, "BackgroundColor3", [1.0, 1.0, 1.0]);
            if bt < 1.0 {
                let base_c = std::array::from_fn::<f32, 3, _>(|k| bg[k] * ic[k] * me.tint[k]);
                let alpha = (1.0 - bt) * (1.0 - it) * me.alpha;
                let paint = |p: Pos2| match &grad {
                    Some(g) => {
                        let (gc, gt) = g.at(p);
                        rgba([base_c[0] * gc[0], base_c[1] * gc[1], base_c[2] * gc[2]], alpha * (1.0 - gt))
                    }
                    None => rgba(base_c, alpha),
                };
                let m = if has_corner {
                    let shape = fill_rounded_aa_mesh_radii(
                        rect,
                        corner_arr,
                        feather,
                        None,
                        egui::TextureId::default(),
                        &|p| if grad.is_some() { Color32::WHITE } else { paint(p) },
                        grad.is_some(),
                    );
                    match &grad {
                        Some(g) => g.mesh(shape, &paint),
                        None => shape,
                    }
                } else {
                    let shape = quad_mesh(
                        rect,
                        Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV),
                        egui::TextureId::default(),
                        &|p| if grad.is_some() { Color32::WHITE } else { paint(p) },
                        1,
                    );
                    match &grad {
                        Some(g) => g.mesh(shape, &paint),
                        None => shape,
                    }
                };
                self.push(Shape::Mesh(m.into()), me);
            }
            return;
        }
        let size = [(rect.width() * self.ctx.pixels_per_point()).ceil().clamp(1.0, 4096.0) as u32,
                    (rect.height() * self.ctx.pixels_per_point()).ceil().clamp(1.0, 4096.0) as u32];
        self.gui.walk_vfs.push(r);
        self.gui.vf_live.insert(r);
        self.gui.vf_size.insert(r, size);
        let tex = self.gui.vf_tex.get(&r).filter(|t| t.1 == size).map(|t| t.0);
        self.gui.vf_walked.insert(r, tex);
        let Some(id) = tex else {
            // (not drawn at this size yet: walked again next frame)
            self.gui.no_cache = Some("viewport frame target");
            return;
        };
        self.gui.walk_vf_meta.push((r, size, id));
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let base_c = std::array::from_fn::<f32, 3, _>(|k| ic[k] * me.tint[k]);
        let alpha = (1.0 - it) * me.alpha;
        let paint = |p: Pos2| match &grad {
            Some(g) => {
                let (gc, gt) = g.at(p);
                rgba([base_c[0] * gc[0], base_c[1] * gc[1], base_c[2] * gc[2]], alpha * (1.0 - gt))
            }
            None => rgba(base_c, alpha),
        };
        let shape = if has_corner {
            rounded_quad_mesh_radii(
                rect,
                uv,
                id,
                &|p| if grad.is_some() { Color32::WHITE } else { paint(p) },
                corner_arr,
                feather,
            )
        } else {
            quad_mesh(rect, uv, id, &|p| if grad.is_some() { Color32::WHITE } else { paint(p) }, 1)
        };
        let m = match &grad {
            Some(g) => g.mesh(shape, &paint),
            None => shape,
        };
        let mut inside = *me;
        inside.clip = me.clip.intersect(rect);
        self.push(Shape::Mesh(m.into()), &inside);
    }
}

/// Resolves the `(family_uri, weight, italic)` font spec for a RichText `Run`
/// given the text object's base font, applying `<font face/family/weight>`,
/// `<b>`, and `<i>`.
fn resolve_run_font(base: &(String, u32, bool), run: &Run) -> (String, u32, bool) {
    let (mut fam, mut weight, mut italic) = if let Some(face) = &run.font_face {
        let trimmed = face.trim();
        if trimmed.contains("://") || trimmed.ends_with(".json") {
            (crate::font_enum::drawn_family(trimmed), base.1, base.2)
        } else {
            legacy_font(trimmed)
        }
    } else {
        base.clone()
    };
    if let Some(w) = run.weight {
        weight = w;
    } else if run.bold && weight < 600 {
        weight = 700;
    }
    if run.italic {
        italic = true;
    }
    if fam.is_empty() {
        fam = base.0.clone();
    }
    (fam, weight, italic)
}

/// UIFlexItem (grow, shrink) ratios:
/// None (0) -> (0, 0), Grow (1) -> (1, 0), Shrink (2) -> (0, 1),
/// Fill (3) -> (1, 1), Custom (4) -> (GrowRatio, ShrinkRatio).
fn flex_ratios(d: &Document, f: Ref) -> (f32, f32) {
    match enum_u32(eff_prop(d, f, "FlexMode")).unwrap_or(0) {
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        3 => (1.0, 1.0),
        4 => (
            num(d, f, "GrowRatio", 0.0).max(0.0),
            num(d, f, "ShrinkRatio", 0.0).max(0.0),
        ),
        _ => (0.0, 0.0),
    }
}

/// A line of a UIListLayout: which of the (sorted) items it holds, and
/// their extent along the fill axis (gaps included) and across it (the
/// largest).
pub(super) struct ListLine {
    pub items: std::ops::Range<usize>,
    pub along: f32,
    pub across: f32,
}

/// The lines of a UIListLayout over `sizes` (the items in layout order):
/// one, unless it `wraps` and they overflow `room` along the fill axis —
/// then each line takes the items that fit, at least one (UIListLayout.Wraps).
pub(super) fn list_lines(sizes: &[egui::Vec2], vertical: bool, wraps: bool, room: f32, gap: f32) -> Vec<ListLine> {
    let along = |s: &egui::Vec2| if vertical { s.y } else { s.x };
    let across = |s: &egui::Vec2| if vertical { s.x } else { s.y };
    let mut lines = Vec::new();
    let mut start = 0;
    let (mut a, mut c) = (0.0f32, 0.0f32);
    for (i, s) in sizes.iter().enumerate() {
        let add = along(s) + if i > start { gap } else { 0.0 };
        if wraps && i > start && a + add > room + 1e-3 {
            lines.push(ListLine { items: start..i, along: a, across: c });
            start = i;
            a = along(s);
            c = across(s);
        } else {
            a += add;
            c = c.max(across(s));
        }
    }
    if !sizes.is_empty() {
        lines.push(ListLine { items: start..sizes.len(), along: a, across: c });
    }
    lines
}

#[cfg(test)]
mod tests {
    #[test]
    fn font_sizes_are_valid_after_scaling() {
        for size in [0.0, f32::NAN, f32::INFINITY, f32::from_bits(1)] {
            assert_eq!(safe_font_size(size), mech::GUI_MIN_FONT_SIZE);
        }
        assert_eq!(safe_font_size(14.0), 14.0);
        assert_eq!(safe_font_size(constrain_font_size(f32::NAN, 0.0, 0.0)), mech::GUI_MIN_FONT_SIZE);
    }

    use super::*;

    /// A GlyphOutline glyph is the glyph's outline stroked `radius` to each
    /// side: `radius` bigger all round, laid out at the same place.
    #[test]
    fn outlined_glyphs_are_the_glyph_grown_by_the_radius() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let job = |outline| {
                let mut job = LayoutJob::simple_singleline("Ao".into(), FontId::proportional(40.0), egui::Color32::WHITE);
                job.sections[0].format.outline = outline;
                job
            };
            let plain = ctx.fonts_mut(|f| f.layout_job(job(None)));
            let ring = ctx.fonts_mut(|f| f.layout_job(job(Some(GlyphOutline { radius: 3.0, join: OutlineJoin::Round }))));
            assert_eq!(plain.size(), ring.size(), "laid out alike");
            for (p, r) in plain.rows[0].row.glyphs.iter().zip(&ring.rows[0].row.glyphs) {
                assert_eq!(p.pos, r.pos);
                let grow = r.uv_rect.size - p.uv_rect.size;
                assert!((grow.x - 6.0).abs() <= 1.5 && (grow.y - 6.0).abs() <= 1.5, "{:?} grew {grow:?}", p.chr);
                let shift = r.uv_rect.offset - p.uv_rect.offset;
                assert!((shift.x + 3.0).abs() <= 1.0 && (shift.y + 3.0).abs() <= 1.0, "{:?} moved {shift:?}", p.chr);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_fit_matches_wrapped_probes() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let mut cache = TextFitCache::default();
            for text in ["Temple Guardian", "longwordwithoutbreaks", "é W", "title\nsecond line", "Lv. 100", "jjjj W"] {
                for width in [6.0, 39.4, 70.3, 70.8, 198.0] {
                    for height in [3.5, 11.3, 31.7, 49.0] {
                        for max in [20.0f32, 100.0] {
                            let build = |size: f32, wrap: bool| {
                                let mut job = LayoutJob::simple(
                                    text.into(), FontId::proportional(size), egui::Color32::WHITE,
                                    if wrap { width } else { f32::INFINITY },
                                );
                                job.sections[0].format.line_height = Some(size);
                                job.round_output_to_gui = false;
                                job
                            };
                            let mut lo = 1i32;
                            let mut hi = (max.floor().max(1.0) as i32) + 1;
                            while lo + 1 < hi {
                                let mid = (lo + hi) / 2;
                                let g = ctx.fonts_mut(|fonts| fonts.layout_job(build(mid as f32, true)));
                                let actual = g.size();
                                if !has_mid_word_break(&g) && actual.x <= width + 0.5 && actual.y <= height + 0.5 {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            let fitted = cache.size(&ctx, egui::vec2(width, height), max, single_line_ascii(text), 1.0, false, build);
                            assert_eq!(fitted, Some(lo as f32), "{text:?} {width}×{height} max {max}");
                        }
                    }
                }
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_scaled_does_not_split_single_word_mid_word() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let mut cache = TextFitCache::default();
            for word in ["Random", "Spectate"] {
                let width = 70.0;
                let height = 180.0;
                let build = |size: f32, wrap: bool| {
                    let mut job = LayoutJob::simple(
                        word.into(), FontId::proportional(size), egui::Color32::WHITE,
                        if wrap { width } else { f32::INFINITY },
                    );
                    job.sections[0].format.line_height = Some(size);
                    job.round_output_to_gui = false;
                    job
                };
                let fitted = cache.size(&ctx, egui::vec2(width, height), 100.0, true, 1.0, false, build).unwrap();
                let g = ctx.fonts_mut(|fonts| fonts.layout_job(build(fitted, true)));
                assert_eq!(g.rows.len(), 1, "{word} at size {fitted} wrapped into {} rows", g.rows.len());
                assert!(!has_mid_word_break(&g), "{word} broke mid-word");
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_scaled_single_line_is_not_shrunk_by_line_height() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let mut cache = TextFitCache::default();
            let width = 360.0;
            let height = 45.0;
            let line_height = 3.0;
            let build = |size: f32, wrap: bool| {
                let mut job = LayoutJob::simple(
                    "<0> Player, Level: 2".into(),
                    FontId::proportional(size),
                    egui::Color32::WHITE,
                    if wrap { width } else { f32::INFINITY },
                );
                job.sections[0].format.line_height = Some(size * line_height);
                job.round_output_to_gui = false;
                job
            };
            let fitted_lh3 = cache
                .size(&ctx, egui::vec2(width, height), 100.0, true, line_height, false, build)
                .unwrap();
            let build_lh1 = |size: f32, wrap: bool| {
                let mut job = LayoutJob::simple(
                    "<0> Player, Level: 2".into(),
                    FontId::proportional(size),
                    egui::Color32::WHITE,
                    if wrap { width } else { f32::INFINITY },
                );
                job.sections[0].format.line_height = Some(size);
                job.round_output_to_gui = false;
                job
            };
            let fitted_lh1 = cache
                .size(&ctx, egui::vec2(width, height), 100.0, true, 1.0, false, build_lh1)
                .unwrap();
            assert_eq!(
                fitted_lh3, fitted_lh1,
                "single-line TextScaled with LineHeight=3 must match LineHeight=1 (got {fitted_lh3} vs {fitted_lh1})"
            );
            assert!(fitted_lh3 >= 24.0, "expected full-box size, got {fitted_lh3}");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn measure_only_probes_lay_out_like_painted_text() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let new = |measure: bool| {
            let mut f = ctx.fonts(|f| Fonts::new(f.options().clone(), probe_font_definitions(f.definitions().clone())));
            f.set_measure_only(measure);
            f
        };
        let (mut painted, mut measured) = (new(false), new(true));
        // (fallback faces: two CJK ideographs and an emoji, made at run time)
        let fallback: String = [0x6f22, 0x5b57, 0x20, 0x1f642].into_iter().filter_map(char::from_u32).collect();
        let mixed = format!("é W {fallback}");
        for text in ["CAUTION\nWET FLOOR", "U", "Temple Guardian", mixed.as_str(), "longwordwithoutbreaks", "jjjj W", "Lv. 100"] {
            for size in [1.0, 7.3, 13.77, 31.5, 64.01, 99.9] {
                for (wrap, rows, ppp) in [(f32::INFINITY, usize::MAX, 1.0), (57.0, usize::MAX, 1.25), (57.0, 1, 1.0), (140.0, 2, 2.0)] {
                    for italics in [false, true] {
                        let mut job = LayoutJob::simple(text.into(), FontId::proportional(size), Color32::WHITE, wrap);
                        job.sections[0].format.line_height = Some(size * 1.1);
                        job.sections[0].format.italics = italics;
                        job.sections[0].format.extra_letter_spacing = size * 0.04;
                        job.wrap.max_rows = rows;
                        job.wrap.overflow_character = (rows != usize::MAX).then_some('…');
                        job.round_output_to_gui = false;
                        let a = painted.with_pixels_per_point(ppp).layout_job(job.clone());
                        let b = measured.with_pixels_per_point(ppp).layout_job(job);
                        let what = format!("{text:?} {size} {wrap} {rows} {ppp}");
                        assert_eq!(a.size(), b.size(), "{what}");
                        assert_eq!(a.intrinsic_size(), b.intrinsic_size(), "{what}");
                        assert_eq!(a.rows.len(), b.rows.len(), "{what}");
                        for (ra, rb) in a.rows.iter().zip(&b.rows) {
                            assert_eq!(ra.pos, rb.pos, "{what}");
                            assert_eq!(ra.size, rb.size, "{what}");
                            let pa: Vec<_> = ra.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width)).collect();
                            let pb: Vec<_> = rb.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width)).collect();
                            assert_eq!(pa, pb, "{what}");
                        }
                    }
                }
            }
        }
        assert!(measured.font_atlas_fill_ratio() < painted.font_atlas_fill_ratio());
    }

    /// The fonts keep text shaped across wrap widths (vendored epaint's
    /// ShapedCache) and shape plans per face: laying the same text out again
    /// at other widths, sizes and pixel densities gives what fresh fonts do.
    #[test]
    fn text_laid_out_again_at_new_widths_matches_fresh_fonts() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let new = || ctx.fonts(|f| Fonts::new(f.options().clone(), probe_font_definitions(f.definitions().clone())));
        let mut warm = new();
        let fallback: String = [0x6f22, 0x5b57, 0x20, 0x1f642].into_iter().filter_map(char::from_u32).collect();
        let mixed = format!("é W {fallback}");
        for pass in 0..3 {
            for text in ["CAUTION\nWET FLOOR", "Temple Guardian Lv. 5", mixed.as_str(), "longwordwithoutbreaks", "a b c d e f g"] {
                for size in [7.3, 13.77, 31.5] {
                    for ppp in [1.0, 1.25] {
                        for wrap in [300.0, 57.0, 140.0, 33.0, f32::INFINITY, 58.0] {
                            let mut job = LayoutJob::simple(text.into(), FontId::proportional(size), Color32::WHITE, wrap);
                            job.sections[0].format.line_height = Some(size * 1.1);
                            job.halign = egui::Align::Center;
                            job.round_output_to_gui = false;
                            let a = warm.with_pixels_per_point(ppp).layout_job(job.clone());
                            let b = new().with_pixels_per_point(ppp).layout_job(job);
                            let what = format!("pass {pass} {text:?} {size} {wrap} {ppp}");
                            assert_eq!(a.size(), b.size(), "{what}");
                            assert_eq!(a.intrinsic_size(), b.intrinsic_size(), "{what}");
                            assert_eq!(a.rows.len(), b.rows.len(), "{what}");
                            for (ra, rb) in a.rows.iter().zip(&b.rows) {
                                assert_eq!((ra.pos, ra.size), (rb.pos, rb.size), "{what}");
                                let ga: Vec<_> = ra.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width, g.line_height, g.font_ascent)).collect();
                                let gb: Vec<_> = rb.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width, g.line_height, g.font_ascent)).collect();
                                assert_eq!(ga, gb, "{what}");
                            }
                        }
                    }
                }
            }
            // (the caches drop entries a while after their last use)
            warm.begin_pass(warm.options().clone());
        }
    }

    #[test]
    fn text_budget_defers_misses_and_resumes_next_frame() {
        let ctx = egui::Context::default();
        let mut cache = TextFitCache::default();
        let job = |text: &str| {
            LayoutJob::simple(text.into(), FontId::proportional(20.0), Color32::WHITE, 100.0)
        };
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            cache.begin_frame(&ctx, true);
            assert!(cache.layout(&ctx, job("cached")).is_some());
            cache.spent[0] = Duration::from_millis(4);
            assert!(cache.layout(&ctx, job("cached")).is_some());
            assert!(cache.layout(&ctx, job("world")).is_none());
            cache.begin_frame(&ctx, true);
            assert!(cache.layout(&ctx, job("world")).is_none());
            cache.set_screen(true);
            assert!(cache.layout(&ctx, job("HUD")).is_some());
            assert_eq!(cache.take_deferred(), 2);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            cache.begin_frame(&ctx, true);
            cache.set_screen(false);
            assert!(cache.layout(&ctx, job("world")).is_some());
        });
        output.textures_delta.clear();
    }

    #[test]
    fn rotate_about_centre() {
        let a = Aff::rotate_about(Pos2::new(10.0, 10.0), 90.0);
        let p = a.apply(Pos2::new(20.0, 10.0));
        assert!(
            (p.x - 10.0).abs() < 1e-4 && (p.y - 20.0).abs() < 1e-4,
            "{p:?}"
        );
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, types::{UDim, UDim2, Enum, Vector2}};

    #[test]
    fn list_fill_expands_a_single_visible_item() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(parent, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("HorizontalAlignment", Enum::from_u32(2))
            .with_property("HorizontalFlex", Enum::from_u32(1))
            .with_property("Padding", UDim::new(0.0, 8)));
        let size = UDim2::new(UDim::new(0.5, 0), UDim::new(0.0, 28));
        let reply = doc.dom.insert(parent, InstanceBuilder::new("TextButton")
            .with_property("Size", size)
            .with_property("AnchorPoint", Vector2::new(0.5, 0.0)));
        doc.dom.insert(parent, InstanceBuilder::new("TextButton")
            .with_property("Size", size)
            .with_property("Visible", false));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::new(20.0, 0.0), egui::vec2(309.7, 30.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let reply_box = &walk.boxes.iter().find(|(r, _)| *r == reply).unwrap().1;
            assert!((reply_box.size[0] - rect.width()).abs() < 0.01);
            assert!((reply_box.pos[0] - rect.left()).abs() < 0.01);
            assert!((reply_box.size[1] - 28.0).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    /// UIListLayout.Wraps: a horizontal list breaks into lines at its
    /// parent's width (five 40 px tiles, 5 px apart, in 100 px: two, two,
    /// one), the lines stacked by the same Padding; HorizontalFlex
    /// SpaceBetween spreads each line's items to its ends and
    /// ItemLineAlignment Stretch gives a short item its line's height. An
    /// AutomaticSize Y holder of such a list is as tall as its lines.
    #[test]
    fn list_wraps_and_flexes() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let tile = |doc: &mut Document, parent: Ref, n: i32, h: i32| {
            doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", n)
                .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, h))))
        };
        let wrap = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(wrap, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("Padding", UDim::new(0.0, 5))
            .with_property("Wraps", true));
        let tiles: Vec<Ref> = (0..5).map(|n| tile(&mut doc, wrap, n, 20)).collect();
        let spread = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(spread, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("Padding", UDim::new(0.0, 5))
            .with_property("Wraps", true)
            .with_property("HorizontalFlex", Enum::from_u32(3))
            .with_property("ItemLineAlignment", Enum::from_u32(4)));
        let a = tile(&mut doc, spread, 0, 20);
        let b = tile(&mut doc, spread, 1, 10);
        let c = tile(&mut doc, spread, 2, 20);
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let holder = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(2)));
        doc.dom.insert(holder, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("Padding", UDim::new(0.0, 5))
            .with_property("Wraps", true));
        for n in 0..5 {
            tile(&mut doc, holder, n, 20);
        }
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            let dn = Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 };
            walk.children(wrap, rect, dn);
            walk.children(spread, rect, dn);
            walk.children(page, rect, dn);
            let b_ = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.clone();
            let at: Vec<[f32; 2]> = tiles.iter().map(|t| b_(*t).pos).collect();
            assert_eq!(at, vec![[0.0, 0.0], [45.0, 0.0], [0.0, 25.0], [45.0, 25.0], [0.0, 50.0]], "wrapped lines");
            // SpaceBetween: a (0) and b (60) at the line's ends, 15 px of
            // room spread into the gap; c alone on the second line, at the
            // start. Stretch: b is 20 tall like its line.
            assert!((b_(a).pos[0] - 0.0).abs() < 0.01 && (b_(b).pos[0] - 60.0).abs() < 0.01, "{:?} {:?}", b_(a).pos, b_(b).pos);
            assert!((b_(c).pos[0] - 0.0).abs() < 0.01 && (b_(c).pos[1] - 25.0).abs() < 0.01, "{:?}", b_(c).pos);
            assert!((b_(b).size[1] - 20.0).abs() < 0.01, "stretched {:?}", b_(b).size);
            let h = b_(holder);
            assert!((h.size[0] - 100.0).abs() < 0.01 && (h.size[1] - 70.0).abs() < 0.01, "AutomaticSize Y holds the three lines: {:?}", h.size);
        });
        out.textures_delta.clear();
    }

    /// UIShadow: a drop shadow of the box — soft over BlurRadius (10 px:
    /// from 5 px inside the box's edge to 5 px out), in its Color at
    /// 1 - Transparency — drawn under the box's background.
    #[test]
    fn ui_shadow_under_the_box() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let frame = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 50)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50))));
        doc.dom.insert(frame, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 10))
            .with_property("Color", Color3::new(1.0, 0.0, 0.0))
            .with_property("Transparency", 0.5f32));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();
            let shadow = walk.items.iter().find(|it| bounds(it).min.x < 46.0).expect("a shadow item");
            let b = bounds(shadow);
            assert!((b.min.x - 45.0).abs() < 0.5 && (b.max.x - 155.0).abs() < 0.5 && (b.min.y - 45.0).abs() < 0.5 && (b.max.y - 105.0).abs() < 0.5, "{b:?}");
            let bg = walk.items.iter().find(|it| (bounds(it).min.x - 50.0).abs() < 0.01 && (bounds(it).max.x - 150.0).abs() < 0.01).expect("the background");
            assert!(shadow.seq < bg.seq, "the shadow is under the box");
            let Shape::Mesh(m) = &shadow.shape else { panic!("a mesh") };
            assert!(m.vertices.iter().all(|v| v.color.g() == 0 && v.color.b() == 0), "red");
            let a = m.vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!((a as i32 - 128).abs() <= 2, "half transparent at the fullest: {a}");
            assert!(m.vertices.iter().any(|v| v.color.a() == 0), "faded out at the edge");
        });
        out.textures_delta.clear();
    }

    /// UIStrokes on a TextLabel: the Border ones go round the box over the
    /// label's own text, ZIndex ascending, each as thick as it says; the
    /// Contextual one outlines the text under it, in its own transparency
    /// even with TextTransparency 1; a disabled one draws nothing.
    #[test]
    fn ui_strokes_on_a_text_label() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let label = doc.dom.insert(page, InstanceBuilder::new("TextLabel")
            .with_property("Text", "Hi")
            .with_property("TextTransparency", 1.0f32)
            .with_property("BackgroundTransparency", 1.0f32)
            .with_property("Position", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 50)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50))));
        let border = |th: f32, z: i32, enabled: bool| InstanceBuilder::new("UIStroke")
            .with_property("ApplyStrokeMode", Enum::from_u32(1))
            .with_property("Thickness", th)
            .with_property("ZIndex", z)
            .with_property("Enabled", enabled);
        doc.dom.insert(label, border(4.0, 2, true).with_property("Color", Color3::new(1.0, 0.0, 0.0)));
        doc.dom.insert(label, border(10.0, 1, true).with_property("Color", Color3::new(0.0, 0.0, 1.0)));
        doc.dom.insert(label, border(30.0, 0, false));
        doc.dom.insert(label, InstanceBuilder::new("UIStroke")
            .with_property("Thickness", 2.0f32)
            .with_property("Color", Color3::new(0.0, 1.0, 0.0)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();
            let ring = |out: f32| {
                walk.items.iter().find(|it| {
                    let b = bounds(it);
                    // (a round corner's feathered edge reaches half a pixel further)
                    matches!(it.shape, Shape::Mesh(_)) && (b.min.x - (50.0 - out)).abs() < 0.6 && (b.max.y - (100.0 + out)).abs() < 0.6
                })
            };
            let red = ring(4.0).expect("the 4 px stroke");
            let blue = ring(10.0).expect("the 10 px stroke");
            assert!(blue.seq < red.seq, "ZIndex 1 under ZIndex 2");
            assert!(walk.items.iter().all(|it| bounds(it).min.x > 30.0), "the disabled 30 px stroke draws nothing");
            let texts: Vec<&Item> = walk.items.iter().filter(|it| matches!(it.shape, Shape::Text(_))).collect();
            assert_eq!(texts.len(), 2, "the outline and the text");
            let Shape::Text(outline) = &texts[0].shape else { unreachable!() };
            let f = &outline.galley.job.sections[0].format;
            assert_eq!(f.outline.map(|o| o.radius), Some(2.0));
            assert_eq!(f.color, Color32::from_rgb(0, 255, 0), "opaque under transparent text");
            assert!(texts[0].seq < texts[1].seq && texts[1].seq < blue.seq, "outline, text, then the border strokes");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn grid_overrides_authored_tab_width() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let folder = doc.dom.insert(parent, InstanceBuilder::new("Folder"));
        let nested = doc.dom.insert(folder, InstanceBuilder::new("Folder"));
        let control = doc.dom.insert(nested, InstanceBuilder::new("TextButton").with_name("Travel").with_property("LayoutOrder", 100i32));
        let mut tabs = Vec::new();
        for name in ["Sound", "Titles"] {
            tabs.push(doc.dom.insert(parent, InstanceBuilder::new("Frame").with_name(name)
                .with_property("Size", UDim2::new(UDim::new(0.326, 0), UDim::new(1.0, 0)))));
        }
        doc.dom.insert(parent, InstanceBuilder::new("UIGridLayout")
            .with_property("CellSize", UDim2::new(UDim::new(0.49, 0), UDim::new(1.0, 0)))
            .with_property("CellPadding", UDim2::new(UDim::new(0.01, 0), UDim::new(0.0, 0)))
            .with_property("FillDirection", Enum::from_u32(1))
            .with_property("HorizontalAlignment", Enum::from_u32(0)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 40.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            assert!(walk.boxes.iter().any(|(r, _)| *r == control), "nested Folder control was skipped");
            let boxes: Vec<_> = tabs.iter().map(|r| &walk.boxes.iter().find(|(k, _)| k == r).unwrap().1).collect();
            assert!((boxes[0].size[0] - 490.0).abs() < 0.01);
            assert!((boxes[1].pos[0] - boxes[0].pos[0] - 500.0).abs() < 0.01);
        });
        // (No renderer here: epaint asserts undelivered font-atlas updates.)
        out.textures_delta.clear();
    }

    /// UIFlexItem in a horizontal UIListLayout: a Grow child takes the room
    /// the others leave (Model Reflect's header: a 16 px button, a 28 px
    /// logo and a Size (0, 28) title that grows); Custom grows by GrowRatio.
    /// A wrapped AutomaticSize X label grows up to its parent's width and
    /// wraps there (Argon's error message).
    #[test]
    fn flex_grow_and_wrapped_automatic_x() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(parent, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(0)));
        let fixed = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 0i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 28))));
        let grow = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 28))));
        doc.dom.insert(grow, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(1)));
        let custom = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 28))));
        doc.dom.insert(custom, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(4)).with_property("GrowRatio", 3.0f32));
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let label = doc.dom.insert(holder, InstanceBuilder::new("TextLabel")
            .with_property("Text", "word ".repeat(60))
            .with_property("TextWrapped", true)
            .with_property("AutomaticSize", Enum::from_u32(3)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(250.0, 30.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            let dn = Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 };
            walk.children(parent, rect, dn);
            walk.children(holder, rect, dn);
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.clone();
            // room 250 - 40 - 0 - 10 = 200: Grow 1 part (50), Custom 3 parts (150)
            assert!((b(fixed).size[0] - 40.0).abs() < 0.01);
            assert!((b(grow).size[0] - 50.0).abs() < 0.01 && (b(grow).pos[0] - 40.0).abs() < 0.01, "{:?}", b(grow).size);
            assert!((b(custom).size[0] - 160.0).abs() < 0.01 && (b(custom).pos[0] - 90.0).abs() < 0.01, "{:?}", b(custom).size);
            let l = b(label);
            assert!(l.size[0] <= 250.0 && l.size[0] > 200.0 && l.size[1] > 40.0, "wrapped at the parent's width: {:?}", l.size);
        });
        out.textures_delta.clear();
    }

    /// A TextScaled label whose new size misses the frame's text budget (a
    /// press's UIScale dip on a slow machine) draws its last text, not
    /// nothing, and is walked again next frame (a menu's tab buttons
    /// went blank on click).
    #[test]
    fn deferred_scaled_text_keeps_its_last_text() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let label = doc.dom.insert(holder, InstanceBuilder::new("TextLabel")
            .with_property("Text", "CODEX")
            .with_property("TextScaled", true)
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let texts = |items: &[Item]| items.iter().filter(|i| i.by == label && matches!(i.shape, Shape::Text(_))).count();
        for (frame, scale) in [(0, 1.0), (1, 0.9)] {
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(120.0, 30.0) * scale);
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                gui.text_fit.begin_frame(ctx, frame == 1);
                gui.no_cache = None;
                if frame == 1 {
                    // This frame's budget is already spent.
                    gui.text_fit.spent = [Duration::from_secs(1); 2];
                }
                let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
                walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                assert_eq!(texts(&walk.items), 1, "frame {frame}: the label's text is drawn");
                if frame == 1 {
                    assert_eq!(walk.gui.no_cache, Some("text deferred"));
                    assert_eq!(walk.gui.text_fit.take_deferred(), 1);
                }
            });
            out.textures_delta.clear();
        }
    }

    /// An AutomaticSize XY bubble of no size with a UISizeConstraint and two
    /// wrapped labels sized by Scale on X (ExpChat's translation notice):
    /// the labels wrap at MaxSize less the padding, and the bubble is as
    /// tall as they are at that width, not a character per line.
    #[test]
    fn automatic_xy_bubble_wraps_at_its_max_width() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let bubble = doc.dom.insert(holder, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(3)));
        doc.dom.insert(bubble, InstanceBuilder::new("UIListLayout")
            .with_property("Padding", UDim::new(0.0, 10)));
        doc.dom.insert(bubble, InstanceBuilder::new("UISizeConstraint")
            .with_property("MaxSize", Vector2::new(300.0, 400.0)));
        doc.dom.insert(bubble, InstanceBuilder::new("UIPadding")
            .with_property("PaddingLeft", UDim::new(0.0, 10))
            .with_property("PaddingRight", UDim::new(0.0, 10))
            .with_property("PaddingTop", UDim::new(0.0, 10))
            .with_property("PaddingBottom", UDim::new(0.0, 10)));
        let label = |order: i32, text: &str| InstanceBuilder::new("TextLabel")
            .with_property("LayoutOrder", order)
            .with_property("Text", text.to_string())
            .with_property("TextSize", 16.0f32)
            .with_property("TextWrapped", true)
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(2));
        let title = doc.dom.insert(bubble, label(0, "Chat translation is on for supported languages"));
        let body = doc.dom.insert(bubble, label(1, &"Messages you send and receive will be translated. ".repeat(2)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 800.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let size = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.size;
            let (b, t, m) = (size(bubble), size(title), size(body));
            assert!(b[0] > 200.0 && b[0] <= 300.0, "the bubble grows to its MaxSize at most: {b:?}");
            assert!((t[0] - (b[0] - 20.0)).abs() < 0.5 && (m[0] - (b[0] - 20.0)).abs() < 0.5, "labels take its width: {t:?} {m:?}");
            assert!(t[1] < 80.0 && m[1] < 120.0, "wrapped at that width, not a character per line: {t:?} {m:?}");
            assert!((b[1] - (t[1] + m[1] + 10.0 + 20.0)).abs() < 0.5, "as tall as they are: {b:?} {t:?} {m:?}");
        });
        out.textures_delta.clear();
    }

    /// A wrapped AutomaticSize XY label in an AutomaticSize XY row of no
    /// size, in a column that fills a horizontal list (UIFlexItem Fill):
    /// the label is one line as wide as its text, not a character per line
    /// (a game details page's title).
    #[test]
    fn wrapped_label_in_auto_row_of_a_fill_column() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let item = doc.dom.insert(holder, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(2)));
        doc.dom.insert(item, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(0)));
        let auto_xy = |name: &str| InstanceBuilder::new("Frame").with_name(name)
            .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(3));
        let column = doc.dom.insert(item, auto_xy("ContentColumn"));
        doc.dom.insert(column, InstanceBuilder::new("UIListLayout"));
        doc.dom.insert(column, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(3)));
        let row = doc.dom.insert(column, auto_xy("Row"));
        doc.dom.insert(row, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(0)));
        let label = doc.dom.insert(row, InstanceBuilder::new("TextLabel")
            .with_property("Text", "A game with a title")
            .with_property("TextSize", 30.0f32)
            .with_property("TextWrapped", true)
            .with_property("AutomaticSize", Enum::from_u32(3)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let size = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.size;
            let (c, l) = (size(column), size(label));
            assert!((c[0] - 900.0).abs() < 0.5, "the column fills the row: {c:?}");
            assert!(l[0] > 150.0 && l[1] < 50.0, "one line as wide as its text: {l:?}");
        });
        out.textures_delta.clear();
    }

    /// A label scrolled far out of its ScrollingFrame draws nothing, yet is
    /// laid out: its box (AbsolutePosition / AbsoluteSize) is where it is.
    #[test]
    fn fully_clipped_label_still_reports_its_box() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let scroll = doc.dom.insert(holder, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 1000))));
        let label = doc.dom.insert(scroll, InstanceBuilder::new("TextLabel")
            .with_property("Text", "far down")
            .with_property("Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 500)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 20))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = walk.boxes.iter().find(|(k, _)| *k == label).expect("the label's box").1;
            assert!((b.pos[1] - 500.0).abs() < 0.5 && (b.size[0] - 80.0).abs() < 0.5, "{b:?}");
            assert!(walk.items.iter().all(|i| i.by != label), "drew the clipped label");
            assert!(walk.items.iter().any(|i| i.by == scroll), "the frame itself draws");
        });
        out.textures_delta.clear();
    }

    /// SizeConstraint RelativeYY / RelativeXX: both scales take the parent's
    /// height / width (DataStore Editor's check box: a 0.6-of-the-row square).
    #[test]
    fn size_constraint_relative_axes() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let yy = doc.dom.insert(parent, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.6, 0), UDim::new(1.0, 0)))
            .with_property("SizeConstraint", Enum::from_u32(2)));
        let xx = doc.dom.insert(parent, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.5, 0), UDim::new(0.25, 0)))
            .with_property("SizeConstraint", Enum::from_u32(1)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 30.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let size = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.size;
            let a = size(yy);
            assert!((a[0] - 18.0).abs() < 0.01 && (a[1] - 30.0).abs() < 0.01, "RelativeYY {a:?}");
            let b = size(xx);
            assert!((b[0] - 100.0).abs() < 0.01 && (b[1] - 50.0).abs() < 0.01, "RelativeXX {b:?}");
        });
        out.textures_delta.clear();
    }

    /// A ScrollingFrame's recorded canvas can be worked out again for a new
    /// CanvasSize (a glide re-reads its range each frame, before the next
    /// layout): the same CanvasSize gives the laid-out canvas, padding
    /// included; a smaller one shrinks it, never below the content area;
    /// an AutomaticCanvasSize axis keeps what its children hold.
    #[test]
    fn scrolling_frame_canvas_for_new_canvas_size() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let sf = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 400))));
        doc.dom.insert(sf, InstanceBuilder::new("UIPadding")
            .with_property("PaddingTop", UDim::new(0.0, 5))
            .with_property("PaddingBottom", UDim::new(0.0, 5)));
        let auto = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticCanvasSize", Enum::from_u32(2)));
        doc.dom.insert(auto, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 250))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 300.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = walk.boxes.iter().find(|(k, _)| *k == sf).unwrap().1;
            let laid = b.canvas.unwrap();
            assert_eq!(b.canvas_for([0.0, 0.0, 0.0, 400.0]), Some(laid), "same CanvasSize");
            assert!((laid[1] - 400.0).abs() < 0.01, "UIPadding is inside the canvas: {laid:?}");
            let small = b.canvas_for([0.0, 0.0, 0.0, 160.0]).unwrap();
            assert!((small[1] - 160.0).abs() < 0.01, "shrunk: {small:?}");
            let tiny = b.canvas_for([0.0, 0.0, 0.0, 10.0]).unwrap();
            assert!((tiny[1] - 100.0).abs() < 0.01, "never below the frame: {tiny:?}");
            let a = walk.boxes.iter().find(|(k, _)| *k == auto).unwrap().1;
            let held = a.canvas_for([0.0, 0.0, 0.0, 0.0]).unwrap();
            assert!((held[1] - 250.0).abs() < 0.01 && Some(held) == a.canvas, "automatic Y holds its child: {held:?}");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn table_layout_row_and_col_major_fill_empty() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let make_table = |doc: &mut Document, major_axis: u32, fc: bool, fr: bool| {
            let tbl = doc.dom.insert(root, InstanceBuilder::new("Frame"));
            let lay = doc.dom.insert(tbl, InstanceBuilder::new("UITableLayout")
                .with_property("MajorAxis", Enum::from_u32(major_axis))
                .with_property("FillEmptySpaceColumns", fc)
                .with_property("FillEmptySpaceRows", fr)
                .with_property("Padding", UDim2::new(UDim::new(0.0, 4), UDim::new(0.0, 6)))
                .with_property("SortOrder", Enum::from_u32(2)));
            let r1 = doc.dom.insert(tbl, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32));
            let c11 = doc.dom.insert(r1, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 35))));
            let c12 = doc.dom.insert(r1, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 20))));
            let r2 = doc.dom.insert(tbl, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32));
            let c21 = doc.dom.insert(r2, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 30), UDim::new(0.0, 40))));
            (tbl, lay, r1, c11, c12, r2, c21)
        };
        let (t_row, l_row, _, rc11, rc12, _, rc21) = make_table(&mut doc, 0, true, false);
        let (t_col, l_col, _, cc11, _, cc2, cc21) = make_table(&mut doc, 1, false, true);
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(220.0, 140.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            let dn = Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 };
            walk.children(t_row, rect, dn);
            walk.children(t_col, rect, dn);
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // RowMajor FC=true: avail_w = 220 - 4 = 216, col_w = [50, 60] scaled by 216/110.
            assert!((b(l_row).size[0] - 220.0).abs() < 0.01 && (b(l_row).size[1] - 81.0).abs() < 0.01);
            assert!((b(rc11).size[0] - 50.0 * 216.0 / 110.0).abs() < 0.02);
            assert!((b(rc12).size[0] - 60.0 * 216.0 / 110.0).abs() < 0.02);
            assert!((b(rc21).size[1] - 40.0).abs() < 0.01);
            // ColumnMajor FR=true scales the major (strip/column) axis: [60, 30] -> avail 216.
            assert!((b(l_col).size[0] - 220.0).abs() < 0.01);
            assert!((b(cc11).size[0] - 60.0 * 216.0 / 90.0).abs() < 0.02);
            assert!((b(cc2).size[0] - 30.0 * 216.0 / 90.0).abs() < 0.02);
            assert!((b(cc21).size[0] - 30.0 * 216.0 / 90.0).abs() < 0.02);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn grid_start_corners_and_constraints() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let lay = doc.dom.insert(parent, InstanceBuilder::new("UIGridLayout")
            .with_property("CellSize", UDim2::new(UDim::new(0.4, 0), UDim::new(0.8, 0)))
            .with_property("CellPadding", UDim2::new(UDim::new(0.0, 5), UDim::new(0.0, 5)))
            .with_property("StartCorner", Enum::from_u32(3)) // BottomRight
            .with_property("SortOrder", Enum::from_u32(2)));
        doc.dom.insert(lay, InstanceBuilder::new("UIAspectRatioConstraint")
            .with_property("AspectRatio", 2.0f32)
            .with_property("AspectType", Enum::from_u32(0)));
        let i1 = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32));
        let i2 = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32));
        let i3 = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 3i32));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 140.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Cell 80x112 aspect-fit 2:1 -> 80x40; 2x2 grid; BottomRight puts i1 at (85,45), i2 at (0,45), i3 at (85,0).
            assert_eq!(b(lay).window, Some([80.0, 40.0]));
            assert_eq!(b(lay).canvas, Some([2.0, 2.0]));
            assert!((b(i1).pos[0] - 85.0).abs() < 0.01 && (b(i1).pos[1] - 45.0).abs() < 0.01);
            assert!((b(i2).pos[0] - 0.0).abs() < 0.01 && (b(i2).pos[1] - 45.0).abs() < 0.01);
            assert!((b(i3).pos[0] - 85.0).abs() < 0.01 && (b(i3).pos[1] - 0.0).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn constraints_order_and_padding_overflow() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        // MinSize > MaxSize ignored.
        let min_gt_max = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(min_gt_max, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(120.0, 90.0))
            .with_property("MaxSize", Vector2::new(60.0, 50.0)));
        // ScaleWithParentSize clamped to parent (200x120) preserving 0.5 ratio -> 60x120.
        let scale_ar = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(scale_ar, InstanceBuilder::new("UIAspectRatioConstraint")
            .with_property("AspectRatio", 0.5f32)
            .with_property("AspectType", Enum::from_u32(1))
            .with_property("DominantAxis", Enum::from_u32(0)));
        // AutomaticSize runs before UISizeConstraint: child 150x80 is clamped to MaxSize 90x50.
        let auto_sc = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("AutomaticSize", Enum::from_u32(3)));
        doc.dom.insert(auto_sc, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(40.0, 30.0))
            .with_property("MaxSize", Vector2::new(90.0, 50.0)));
        doc.dom.insert(auto_sc, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 150), UDim::new(0.0, 80))));
        // UIPadding overflow flips rect cleanly: 100x60 with L=70,R=70,T=40,B=40 -> pos(30,20) size(40,20).
        let pad_box = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 60))));
        doc.dom.insert(pad_box, InstanceBuilder::new("UIPadding")
            .with_property("PaddingLeft", UDim::new(0.0, 70))
            .with_property("PaddingRight", UDim::new(0.0, 70))
            .with_property("PaddingTop", UDim::new(0.0, 40))
            .with_property("PaddingBottom", UDim::new(0.0, 40)));
        let inside = doc.dom.insert(pad_box, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            assert_eq!(b(min_gt_max).size, [100.0, 100.0]);
            assert!((b(scale_ar).size[0] - 60.0).abs() < 0.01 && (b(scale_ar).size[1] - 120.0).abs() < 0.01);
            assert_eq!(b(auto_sc).size, [150.0, 80.0]);
            assert_eq!(b(inside).pos, [30.0, 20.0]);
            assert_eq!(b(inside).size, [40.0, 20.0]);
        });
        out.textures_delta.clear();
    }

    /// A UIScale of 0 (a GUI tweened in from nothing) over a UISizeConstraint
    /// left at its infinite MaxSize: infinity × 0 is NaN, which `clamp`
    /// panicked on (issue #43). Everything under it is 0 × 0.
    #[test]
    fn size_constraint_under_zero_uiscale() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let popup = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 60))));
        doc.dom.insert(popup, InstanceBuilder::new("UIScale").with_property("Scale", 0.0f32));
        let inner = doc.dom.insert(popup, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 40))));
        doc.dom.insert(inner, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(10.0, 10.0)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            assert_eq!(b(popup).size, [0.0, 0.0]);
            assert_eq!(b(inner).size, [0.0, 0.0]);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn scrolling_frame_insets_gutter_and_direction() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let sf = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 180), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 300)))
            .with_property("ScrollBarThickness", 16i32)
            .with_property("VerticalScrollBarInset", Enum::from_u32(2))
            .with_property("VerticalScrollBarPosition", Enum::from_u32(1)));
        let child = doc.dom.insert(sf, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.5, 0))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // gutter = 16 + 1 = 17 -> acs = (163, 300), aws = (163, 100), child shifted right by 17.
            assert_eq!(b(sf).canvas, Some([163.0, 300.0]));
            assert_eq!(b(sf).window, Some([163.0, 100.0]));
            assert_eq!(b(child).pos, [17.0, 0.0]);
            assert_eq!(b(child).size, [163.0, 150.0]);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn page_layout_slots_and_circular_wrap() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let lay = doc.dom.insert(parent, InstanceBuilder::new("UIPageLayout")
            .with_property("Padding", UDim::new(0.0, 10))
            .with_property("Circular", true)
            .with_property("SortOrder", Enum::from_u32(2)));
        let p: Vec<Ref> = (1..=4).map(|i| {
            doc.dom.insert(parent, InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", i)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))))
        }).collect();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Default Horizontal, stride = 210, acs = (4*200 + 3*10, 120) = (830, 120).
            // Circular initial (dir=0): slots [0, +1, -2, -1].
            assert_eq!(b(lay).size, [830.0, 120.0]);
            assert_eq!(b(p[0]).pos[0], 0.0);
            assert_eq!(b(p[1]).pos[0], 210.0);
            assert_eq!(b(p[2]).pos[0], -420.0);
            assert_eq!(b(p[3]).pos[0], -210.0);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn list_flex_shrink_and_size_constraint_clamp() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(parent, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("SortOrder", Enum::from_u32(2)));
        let a = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 20))));
        doc.dom.insert(a, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(2)));
        doc.dom.insert(a, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(80.0, 0.0))
            .with_property("MaxSize", Vector2::new(200.0, 200.0)));
        let b_ref = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 20))));
        doc.dom.insert(b_ref, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(2)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(140.0, 40.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bx = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Overflow = 60: `a` hits MinSize 80 (shrinks 20), `b` absorbs remaining 40 -> 60.
            assert!((bx(a).size[0] - 80.0).abs() < 0.01);
            assert!((bx(b_ref).size[0] - 60.0).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn hide_core_gui_hides_core_ui_while_keeping_player_gui() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let players = doc.find_child(root, "Players").unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("Players")));
        let lp = doc.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        doc.dom.get_by_ref_mut(players).unwrap().properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        let pg = doc.dom.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let game_sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("GameHud"));
        let game_frame = doc.dom.insert(
            game_sg,
            InstanceBuilder::new("Frame")
                .with_name("HudFrame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 40))),
        );
        let core = doc.find_child(root, "CoreGui").unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("CoreGui")));
        let topbar_sg = doc.dom.insert(core, InstanceBuilder::new("ScreenGui").with_name("TopBarApp"));
        let topbar_frame = doc.dom.insert(
            topbar_sg,
            InstanceBuilder::new("Frame")
                .with_name("TopBarFrame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 96), UDim::new(0.0, 44))),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));

        // Default: both PlayerGui and CoreGui are drawn.
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
        assert!(gui.layout.contains_key(&game_frame), "PlayerGui frame should be laid out");
        assert!(gui.layout.contains_key(&topbar_frame), "CoreGui frame should be laid out when shown");

        // Hidden: CoreGui is omitted and pruned from layout while PlayerGui remains.
        gui.hide_core_gui = true;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
        assert!(gui.layout.contains_key(&game_frame), "PlayerGui frame should remain visible");
        assert!(!gui.layout.contains_key(&topbar_frame), "CoreGui frame should be hidden");

        // Toggled back on: CoreGui returns immediately.
        gui.hide_core_gui = false;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
        assert!(gui.layout.contains_key(&game_frame));
        assert!(gui.layout.contains_key(&topbar_frame), "CoreGui frame should return when re-enabled");
    }

    /// A place with a local player's PlayerGui, and one frame of drawing it.
    fn player_gui_doc() -> (Document, Ref) {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let players = doc.find_child(root, "Players").unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("Players")));
        let lp = doc.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        doc.dom.get_by_ref_mut(players).unwrap().properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        let pg = doc.dom.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        (doc, pg)
    }

    fn draw_once(gui: &mut Gui, doc: &Document) {
        let ctx = egui::Context::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
    }

    /// AnchorPoint places as if clamped to [0, 1]: a crosshair pip with
    /// AnchorPoint (2, 1) sits where (1, 1) puts it, as in a Roblox client.
    #[test]
    fn anchor_point_past_one_places_as_one() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2, Vector2};
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let pip = doc.dom.insert(sg, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 100)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 15), UDim::new(0.0, 2)))
            .with_property("AnchorPoint", Vector2::new(2.0, 1.0)));
        let mut gui = Gui::default();
        draw_once(&mut gui, &doc);
        let b = gui.layout.get(&pip).expect("pip laid out");
        assert!((b.pos[0] - 35.0).abs() < 0.01, "left edge {} (AnchorPoint X 2 as 1: 50 - 15)", b.pos[0]);
    }

    /// A UIListLayout's child doesn't turn by its Rotation; its unlaid
    /// sibling does (Studio: AbsoluteRotation 0 and 45).
    #[test]
    fn a_layout_child_does_not_turn() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2};
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let row = doc.dom.insert(sg, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 50))));
        doc.dom.insert(row, InstanceBuilder::new("UIListLayout"));
        let size = UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20));
        let laid = doc.dom.insert(row, InstanceBuilder::new("ImageLabel").with_property("Size", size).with_property("Rotation", 45.0f32));
        let free = doc.dom.insert(sg, InstanceBuilder::new("ImageLabel").with_property("Size", size).with_property("Rotation", 45.0f32));
        let mut gui = Gui::default();
        draw_once(&mut gui, &doc);
        assert_eq!(gui.layout.get(&laid).expect("laid").rot, 0.0);
        assert!((gui.layout.get(&free).expect("free").rot - 45.0).abs() < 1e-3);
    }

    /// ScreenGuis of one DisplayOrder: the one enabled last draws on top, even
    /// when it came into the PlayerGui first (a game's menu over its HUD).
    #[test]
    fn screen_gui_enabled_last_draws_on_top_of_its_display_order() {
        use rbx_dom_weak::InstanceBuilder;
        let (mut doc, pg) = player_gui_doc();
        let menu = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("Menu").with_property("Enabled", false));
        let hud = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("Hud"));
        let mut gui = Gui::default();
        draw_once(&mut gui, &doc);
        doc.dom.get_by_ref_mut(menu).unwrap().properties.insert("Enabled".into(), Variant::Bool(true));
        draw_once(&mut gui, &doc);
        let at = |r: Ref| gui.layout_roots.iter().position(|g| *g == r).expect("drawn");
        assert!(at(menu) > at(hud), "menu under the HUD: {:?}", gui.layout_roots);
    }

    #[test]
    fn canvas_group_clips_descendants_even_when_clips_descendants_is_false() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg_parent = doc.find_child(root, "StarterGui").unwrap();
        let screen = doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            screen,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Position", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 30)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 80)))
                .with_property("ClipsDescendants", false),
        );
        let overflow = doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 50)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 70))),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut child_clip = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(screen, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            child_clip = walk.hits.iter().find(|h| h.r == overflow).and_then(|h| h.clip);
        });
        out.textures_delta.clear();
        assert_eq!(
            child_clip,
            Some(Rect::from_min_size(Pos2::new(20.0, 30.0), egui::vec2(100.0, 80.0))),
            "CanvasGroup must clip descendants to its bounds even with ClipsDescendants=false",
        );
    }

    #[test]
    fn textbox_placeholder_does_not_expand_automatic_size_x() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{Enum, UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg_parent = doc.find_child(root, "StarterGui").unwrap();
        let screen = doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui"));
        let container = doc.dom.insert(
            screen,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 74), UDim::new(0.0, 32))),
        );
        let tb = doc.dom.insert(
            container,
            InstanceBuilder::new("TextBox")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3)) // XY
                .with_property("Text", "")
                .with_property("PlaceholderText", "Tap here to chat with everyone"),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut tb_w = 0.0;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(screen, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            tb_w = walk.boxes.iter().find(|(k, _)| *k == tb).unwrap().1.size[0];
        });
        out.textures_delta.clear();
        assert!(
            tb_w <= 74.5,
            "empty TextBox PlaceholderText must not widen AutomaticSize.X past its 74px container (got {tb_w})"
        );
    }

    #[test]
    fn drop_shadow_frame_and_negative_size_styled_button_match_studio() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{Enum, UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg_parent = doc.find_child(root, "StarterGui").unwrap();
        let screen = doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui"));
        let main = doc.dom.insert(
            screen,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 320)))
                .with_property("Style", Enum::from_u32(6)), // FrameStyle.DropShadow
        );
        let container = doc.dom.insert(
            main,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 30)))
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, -30))),
        );
        let exit = doc.dom.insert(
            main,
            InstanceBuilder::new("TextButton")
                .with_property("Position", UDim2::new(UDim::new(1.0, 12), UDim::new(0.0, -12)))
                .with_property("Size", UDim2::new(UDim::new(0.0, -30), UDim::new(0.0, 30)))
                .with_property("Style", Enum::from_u32(3)) // ButtonStyle.RobloxRoundButton
                .with_property("Text", "X"),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut container_box = GuiBox::default();
        let mut exit_box = GuiBox::default();
        let mut exit_hit_rect = Rect::NOTHING;
        let mut exit_painted = false;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(screen, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            container_box = walk.boxes.iter().find(|(k, _)| *k == container).unwrap().1;
            exit_box = walk.boxes.iter().find(|(k, _)| *k == exit).unwrap().1;
            let hit = walk.hits.iter().find(|h| h.r == exit).unwrap();
            exit_hit_rect = hit.rect;
            exit_painted = hit.painted;
        });
        out.textures_delta.clear();
        // DropShadow insets children by 8 px on all 4 sides: 200-16 = 184, 320-16-30 = 274.
        assert!((container_box.pos[0] - 108.0).abs() < 0.1, "container x={}", container_box.pos[0]);
        assert!((container_box.pos[1] - 88.0).abs() < 0.1, "container y={}", container_box.pos[1]);
        assert!((container_box.size[0] - 184.0).abs() < 0.1, "container w={}", container_box.size[0]);
        assert!((container_box.size[1] - 274.0).abs() < 0.1, "container h={}", container_box.size[1]);
        // Negative-width Exit button preserves signed AbsoluteSize (-30, 30) while painting & hit-testing a 30x30 box.
        assert!((exit_box.size[0] - (-30.0)).abs() < 0.1);
        assert!((exit_hit_rect.width() - 30.0).abs() < 0.1, "exit hit w={}", exit_hit_rect.width());
        assert!((exit_hit_rect.height() - 30.0).abs() < 0.1, "exit hit h={}", exit_hit_rect.height());
        assert!((exit_hit_rect.max.x - 304.0).abs() < 0.1, "exit right={}", exit_hit_rect.max.x);
        assert!(exit_painted, "styled negative-width Exit button must paint its background");
    }

    fn walk_boxes(doc: &Document, parent: Ref, size: [f32; 2]) -> HashMap<Ref, GuiBox> {
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(size[0], size[1]));
        let mut input = DrawIn { render_state: None, doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut map = HashMap::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(parent, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            for (r, b) in walk.boxes {
                map.insert(r, b);
            }
        });
        out.textures_delta.clear();
        map
    }

    #[test]
    fn gradient_45deg_pixel_space_wide_rect() {
        let wide = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 50.0));
        let (center, dir, full_len) = grad_basis(wide, 45.0_f32.to_radians(), [0.0, 0.0]);
        let t_at = |p: Pos2| ((p - center).dot(dir) / full_len + 0.5).clamp(0.0, 1.0);
        // Along a 45° gradient in pixel space, moving (+10, -10) is perpendicular to the gradient axis (1, 1),
        // so both points must sample the exact same gradient t!
        let a = t_at(Pos2::new(200.0, 25.0));
        let b = t_at(Pos2::new(210.0, 15.0));
        assert!((a - b).abs() < 1e-4, "45° gradient must be constant along (1, -1) in pixel space: a={a} b={b}");
        let c = t_at(Pos2::new(210.0, 35.0));
        assert!(c > a + 0.01, "45° gradient must advance along (1, 1) in pixel space: a={a} c={c}");
    }

    #[test]
    fn uicorner_four_individual_radii_and_sdf() {
        let r = Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 100.0));
        let radii = clamp_corner_radii(r, [40.0, 0.0, 20.0, 0.0]);
        assert_eq!(radii, [40.0, 0.0, 20.0, 0.0]);
        // Top-left is rounded (r=40): (2, 2) is outside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(2.0, 2.0)) > 0.0);
        // Top-right is sharp (r=0): (98, 2) is inside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(98.0, 2.0)) <= 0.0);
        // Bottom-right is rounded (r=20): (98, 98) is outside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(98.0, 98.0)) > 0.0);
        // Bottom-left is sharp (r=0): (2, 98) is inside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(2.0, 98.0)) <= 0.0);
    }

    #[test]
    fn border_mode_middle_and_inset_shrink_children() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui"));
        let make = |doc: &mut Document, mode: u32| {
            let f = doc.dom.insert(
                sg,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
                    .with_property("BorderSizePixel", 10i32)
                    .with_property("BorderMode", Enum::from_u32(mode)),
            );
            let c = doc.dom.insert(
                f,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
            c
        };
        let c_out = make(&mut doc, 0);
        let c_mid = make(&mut doc, 1);
        let c_in = make(&mut doc, 2);
        let boxes = walk_boxes(&doc, sg, [400.0, 400.0]);
        assert_eq!(boxes[&c_out].size, [100.0, 100.0]);
        assert_eq!(boxes[&c_mid].size, [90.0, 90.0]);
        assert_eq!(boxes[&c_mid].pos, [5.0, 5.0]);
        assert_eq!(boxes[&c_in].size, [80.0, 80.0]);
        assert_eq!(boxes[&c_in].pos, [10.0, 10.0]);
    }

    #[test]
    fn grid_layout_multi_cell_span_occupancy() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui"));
        let box_f = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 320), UDim::new(0.0, 320))),
        );
        let gl = doc.dom.insert(
            box_f,
            InstanceBuilder::new("UIGridLayout")
                .with_property("CellSize", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
                .with_property("CellPadding", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10)))
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        let big = doc.dom.insert(box_f, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32));
        doc.dom.insert(
            big,
            InstanceBuilder::new("UISizeConstraint")
                .with_property("MinSize", Vector2::new(200.0, 200.0)),
        );
        let b = doc.dom.insert(box_f, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32));
        let c = doc.dom.insert(box_f, InstanceBuilder::new("Frame").with_property("LayoutOrder", 3i32));
        let boxes = walk_boxes(&doc, sg, [400.0, 400.0]);
        assert_eq!(boxes[&big].pos, [0.0, 0.0]);
        assert_eq!(boxes[&big].size, [210.0, 210.0]);
        // Next two 1x1 cells must occupy col 2 row 0 and col 2 row 1 without overlapping the 2x2 cell!
        assert_eq!(boxes[&b].pos, [220.0, 0.0]);
        assert_eq!(boxes[&c].pos, [220.0, 110.0]);
        assert_eq!(boxes[&gl].size, [320.0, 210.0]);
    }

    #[test]
    fn list_layout_flex_fill_leftover_alignment_and_cross_shrink() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui"));
        // 1. HorizontalFlex = Fill with MaxSize leaving leftover space -> Right alignment shifts items right.
        let bar = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 300), UDim::new(0.0, 40))),
        );
        doc.dom.insert(
            bar,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("HorizontalFlex", Enum::from_u32(1))
                .with_property("HorizontalAlignment", Enum::from_u32(2)), // Right
        );
        let item = doc.dom.insert(
            bar,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 40))),
        );
        doc.dom.insert(
            item,
            InstanceBuilder::new("UISizeConstraint")
                .with_property("MaxSize", Vector2::new(100.0, 40.0)),
        );
        let boxes = walk_boxes(&doc, sg, [400.0, 200.0]);
        assert_eq!(boxes[&item].size[0], 100.0);
        assert_eq!(boxes[&item].pos[0], 200.0, "leftover 200px must right-align item to x=200");
    }

    #[test]
    fn richtext_comments_mark_smallcaps_and_max_visible_graphemes() {
        let runs = rich_runs("Hi<!-- hidden --><mark color=\"#ff0000\">ok</mark><stroke color=\"#00ff88\" thickness=\"3\">Stroked</stroke><sc>ab</sc>!");
        let combined: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(combined, "HiokStrokedAB!");
        assert!(runs.iter().any(|r| r.text == "ok" && r.mark_color == Some([1.0, 0.0, 0.0])));
        assert!(runs.iter().any(|r| r.text == "Stroked" && r.stroke_thickness == Some(3.0) && r.stroke_color.is_some()));
        assert!(runs.iter().any(|r| r.text == "AB" && r.smallcaps));
        let trunc = truncate_runs_graphemes(runs, 4);
        let combined_t: String = trunc.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(combined_t, "Hiok");
    }

    #[test]
    fn richtext_stroke_tag_emits_outlined_galley() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        doc.dom.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 400), UDim::new(0.0, 60)))
                .with_property("RichText", true)
                .with_property("TextSize", 22.0f32)
                .with_property("Text", r##"Visible | <stroke color="#00FF88" thickness="3">Stroked</stroke> | End"##),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 60.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            let text_shapes: Vec<_> = walk.items.iter().filter_map(|it| match &it.shape {
                Shape::Text(ts) => Some(ts),
                _ => None,
            }).collect();
            assert_eq!(text_shapes.len(), 2, "expected stroke galley + fill galley, got {}", text_shapes.len());
            let stroke_galley = &text_shapes[0].galley;
            let green_verts = stroke_galley.rows.iter().flat_map(|r| r.row.visuals.mesh.vertices.iter()).filter(|v| v.color.g() > 200 && v.color.r() < 20).count();
            assert!(green_verts > 0, "expected green outlined vertices on Stroked run, sections={:?}", stroke_galley.job.sections);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn legacy_text_stroke_emits_four_diagonal_one_px_passes() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let holder = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 60))),
        );
        doc.dom.insert(holder, InstanceBuilder::new("UIScale").with_property("Scale", 2.0f32));
        doc.dom.insert(
            holder,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("TextSize", 20.0f32)
                .with_property("Text", "Prompt")
                .with_property("TextStrokeTransparency", 0.55f32),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            let text_shapes: Vec<_> = walk.items.iter().filter_map(|it| match &it.shape {
                Shape::Text(ts) => Some(ts),
                _ => None,
            }).collect();
            assert_eq!(text_shapes.len(), 5, "expected 4 legacy stroke passes + 1 fill pass, got {}", text_shapes.len());
            let fill_pos = text_shapes[4].pos;
            let offsets: Vec<(i32, i32)> = text_shapes[..4]
                .iter()
                .map(|ts| ((ts.pos.x - fill_pos.x).round() as i32, (ts.pos.y - fill_pos.y).round() as i32))
                .collect();
            assert_eq!(offsets, vec![(-1, -1), (1, -1), (-1, 1), (1, 1)]);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn legacy_text_stroke_respects_text_transparency() {
        let render = |tt: f32, st: f32| -> Vec<(Color32, Option<Color32>)> {
            let (mut doc, pg) = player_gui_doc();
            let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
            doc.dom.insert(
                sg,
                InstanceBuilder::new("TextLabel")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 60)))
                    .with_property("TextSize", 20.0f32)
                    .with_property("Text", "You killed")
                    .with_property("TextTransparency", tt)
                    .with_property("TextStrokeTransparency", st),
            );
            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut shapes = Vec::new();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
                walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
                for it in &walk.items {
                    if let Shape::Text(ts) = &it.shape {
                        shapes.push((ts.fallback_color, ts.override_text_color));
                    }
                }
            });
            out.textures_delta.clear();
            shapes
        };

        // Fully transparent text hides legacy TextStroke even when TextStrokeTransparency = 0.
        let hidden = render(1.0, 0.0);
        assert_eq!(hidden.len(), 1, "expected no legacy stroke passes when TextTransparency = 1");
        assert_eq!(hidden[0].0.a(), 0);

        // Semi-transparent text scales legacy TextStroke alpha by (1 - TextTransparency).
        let faded = render(0.5, 0.0);
        assert_eq!(faded.len(), 5, "expected 4 legacy stroke passes + 1 fill pass");
        for (fallback, override_col) in &faded[..4] {
            let a = override_col.unwrap_or(*fallback).a();
            assert!((a as i32 - 128).abs() <= 1, "expected stroke alpha ~128, got {a}");
        }
    }

    #[test]
    fn canvas_group_offscreen_compositing_and_memo_replay() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 120)))
                .with_property("GroupTransparency", 0.5f32),
        );
        doc.dom.insert(cg, InstanceBuilder::new("UICorner").with_property("CornerRadius", UDim::new(0.0, 16)));
        doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 80))),
        );
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        // Frame 1: builds offscreen buffer and records memo without panicking.
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg));
        // Frame 2: replays cached memo cleanly.
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg));
    }

    #[test]
    fn canvas_group_with_viewport_frame_preserves_live_texture_silhouette_and_gradient() {
        use rbx_dom_weak::types::{Color3, NumberSequence, NumberSequenceKeypoint};
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 200)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.0f32),
        );
        doc.dom.insert(
            cg,
            InstanceBuilder::new("UIGradient")
                .with_property("Rotation", 90.0f32)
                .with_property(
                    "Transparency",
                    NumberSequence {
                        keypoints: vec![
                            NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                            NumberSequenceKeypoint::new(0.8, 0.0, 0.0),
                            NumberSequenceKeypoint::new(1.0, 1.0, 0.0),
                        ],
                    },
                ),
        );
        let vf = doc.dom.insert(
            cg,
            InstanceBuilder::new("ViewportFrame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("ImageColor3", Color3::new(0.0, 0.0, 0.0)),
        );
        doc.dom.insert(vf, InstanceBuilder::new("WorldModel"));

        let vf_tex_id = egui::TextureId::User(42);
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        gui.vf_tex.insert(vf, (vf_tex_id, [200, 200]));

        let ctx = egui::Context::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn {
            render_state: None,
            doc: &doc,
            cam: &cam,
            rect,
            store: &mut store,
            doc_dir: None,
            playing: false,
            fixed_step: true,
            roots: Default::default(),
        };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk {
                gui: &mut gui,
                ctx: ui.ctx(),
                input: &mut input,
                items: Vec::new(),
                hits: Vec::new(),
                seq: 0,
                boxes: Vec::new(),
                global_z: false,
                abs_offset: [0.0; 2],
                screen: None,
                fullscreen_ext: None,
                cur: Ref::none(),
                rec: Vec::new(),
                replaying: 0,
                table_cells: HashMap::new(),
            };
            walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            // Must NOT bake the GPU ViewportFrame into a CPU CanvasGroup texture (which turned it into a solid black box).
            assert!(!walk.gui.canvas_groups.contains_key(&cg));
            let vf_meshes: Vec<&Mesh> = walk
                .items
                .iter()
                .filter_map(|it| match &it.shape {
                    Shape::Mesh(m) if m.texture_id == vf_tex_id => Some(m.as_ref()),
                    _ => None,
                })
                .collect();
            assert_eq!(vf_meshes.len(), 1, "expected live ViewportFrame mesh to pass through with User texture id");
            let m = vf_meshes[0];
            assert!(!m.vertices.is_empty());
            // Black silhouette RGB must stay (0, 0, 0), never overwritten to white by the gradient.
            for v in &m.vertices {
                assert_eq!((v.color.r(), v.color.g(), v.color.b()), (0, 0, 0), "silhouette RGB corrupted: {:?}", v.color);
            }
            // Top of the portrait is opaque (alpha=255); bottom edge fades to transparent (alpha=0).
            let top_a = m.vertices.iter().filter(|v| v.pos.y < 1.0).map(|v| v.color.a()).max().unwrap();
            let bot_a = m.vertices.iter().filter(|v| v.pos.y > 199.0).map(|v| v.color.a()).max().unwrap();
            assert_eq!(top_a, 255, "top should be opaque");
            assert_eq!(bot_a, 0, "bottom edge should fade to transparent");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn nested_canvas_group_preserves_inner_pixels() {
        use rbx_dom_weak::types::Color3;
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let outer = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 120)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.5f32),
        );
        let inner = doc.dom.insert(
            outer,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 60)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.5f32),
        );
        doc.dom.insert(
            inner,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("BackgroundColor3", Color3::new(1.0, 0.0, 0.0)),
        );
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&inner));
        assert!(gui.canvas_groups.contains_key(&outer));
        let outer_id = gui.canvas_groups[&outer].id();
        let outer_img = gui.canvas_group_cpu.get(&outer_id).expect("outer CPU mirror");
        let px = outer_img.pixels[10 * outer_img.size[0] + 10];
        // Red frame at 50% inner GroupTransparency should remain red (g=0, b=0) with ~50% alpha, not white.
        assert!(px.r() > 100 && px.g() == 0 && px.b() == 0 && px.a() > 100 && px.a() < 150, "unexpected pixel: {px:?}");
    }

    #[test]
    fn canvas_group_color_only_tinting_and_rotated_clips_descendants() {
        use rbx_dom_weak::types::Color3;
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        // GroupColor3-only tinting (GroupTransparency=0, no UICorner, no UIGradient) must still composite offscreen.
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 120)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.0f32)
                .with_property("GroupColor3", Color3::new(0.5, 0.5, 0.5)),
        );
        // Rotated ClipsDescendants frame inside the CanvasGroup.
        let clip_frame = doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 30), UDim::new(0.0, 30)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40)))
                .with_property("Rotation", 45.0f32)
                .with_property("ClipsDescendants", true)
                .with_property("BackgroundTransparency", 1.0f32),
        );
        doc.dom.insert(
            clip_frame,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, -40), UDim::new(0.0, -40)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 120)))
                .with_property("BackgroundColor3", Color3::new(1.0, 1.0, 1.0)),
        );
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg), "GroupColor3-only CanvasGroup must composite offscreen");
        let id = gui.canvas_groups[&cg].id();
        let img = gui.canvas_group_cpu.get(&id).expect("CPU mirror");
        let w = img.size[0];
        // Center of the rotated 40x40 clip frame at (50, 50) is filled white.
        assert_eq!(img.pixels[50 * w + 50].a(), 255, "center inside rotated ClipsDescendants should be opaque");
        // Point at (5, 5) is inside the oversized child frame but outside the rotated clip frame -> must be clipped!
        assert_eq!(img.pixels[5 * w + 5].a(), 0, "outside rotated ClipsDescendants inside CanvasGroup must be clipped");
    }

    #[test]
    fn scrolling_frame_automatic_canvas_scale_uses_window_size() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(
            root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 409), UDim::new(0.0, 284))),
        );
        let sf = doc.dom.insert(
            holder,
            InstanceBuilder::new("ScrollingFrame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.911, 0)))
                .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                .with_property("AutomaticCanvasSize", Enum::from_u32(2))
                .with_property("ScrollBarThickness", 0i32),
        );
        let grid = doc.dom.insert(
            sf,
            InstanceBuilder::new("UIGridLayout")
                .with_property("CellSize", UDim2::new(UDim::new(0.1649, 0), UDim::new(0.261, 0)))
                .with_property("CellPadding", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("FillDirection", Enum::from_u32(0)),
        );
        let mut cells = Vec::new();
        for i in 0..54 {
            cells.push(doc.dom.insert(
                sf,
                InstanceBuilder::new("Frame").with_property("LayoutOrder", i),
            ));
        }
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(409.0, 284.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let sfb = walk.boxes.iter().find(|(k, _)| *k == sf).unwrap().1;
            let gb = walk.boxes.iter().find(|(k, _)| *k == grid).unwrap().1;
            let c1 = walk.boxes.iter().find(|(k, _)| *k == cells[0]).unwrap().1;
            let c7 = walk.boxes.iter().find(|(k, _)| *k == cells[6]).unwrap().1;
            assert!((sfb.canvas.unwrap()[1] - 607.74).abs() < 0.2, "canvas={:?}", sfb.canvas);
            assert!((gb.size[1] - 607.74).abs() < 0.2, "grid content={:?}", gb.size);
            assert!((c1.size[0] - 67.44).abs() < 0.1 && (c1.size[1] - 67.53).abs() < 0.1, "cell must be square, got {:?}", c1.size);
            assert!((c7.pos[1] - 67.53).abs() < 0.1, "row 2 y={:?}", c7.pos);
        });
        out.textures_delta.clear();
    }

}
