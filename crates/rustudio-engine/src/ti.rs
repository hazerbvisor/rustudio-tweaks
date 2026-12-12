//! Tabler Icons (MIT, https://tabler.io/icons; app/assets/tabler, credited
//! in CREDITS.md): the outline and filled icon fonts, drawn by name. Every
//! ribbon, menu and Explorer icon comes from this one set so they read as
//! one family; colours are rustudio's own.
//!
//! Declarative Icon Packs and Font Packs (Phase 1 addons) layer cleanly on top:
//! - [`IconPackOverlay`] provides UI icon glyph/color remaps, custom PNG bitmaps
//!   (lazy-decoded and cached in `ctx.data_mut` keyed by [`icon_pack_rev`]), and
//!   custom icon font codepoints with automatic fallback to bundled Tabler.
//! - [`FontPackOverrides`] lets [`install_with_overrides`] hot-swap UI and code
//!   fonts at runtime while keeping Builder Sans / Builder Mono and fallback
//!   fonts appended after addon fonts so no glyph becomes tofu.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use egui::{Align2, Color32, FontFamily, FontId, Painter, Rect};

const OUTLINE: &[u8] = include_bytes!("../../../assets/tabler/tabler-icons.ttf");
const FILLED: &[u8] = include_bytes!("../../../assets/tabler/tabler-icons-filled.ttf");

/// Active UI icon & custom icon-font overlay applied by an Icon Pack addon.
#[derive(Clone, Debug, Default)]
pub struct IconPackOverlay {
    pub outline_codepoints: HashMap<String, char>,
    pub filled_codepoints: HashMap<String, char>,
    /// UI icon glyph/color overrides keyed by original icon name.
    pub ui_glyphs: HashMap<String, (Option<String>, Option<Color32>)>,
    /// UI icon bitmap PNG/JPEG bytes keyed by original icon name.
    pub ui_images: HashMap<String, Arc<[u8]>>,
}

/// Optional font byte overrides supplied by a Font Pack and/or Icon Pack addon.
#[derive(Clone, Debug, Default)]
pub struct FontPackOverrides {
    pub ui_regular: Option<Vec<u8>>,
    pub ui_medium: Option<Vec<u8>>,
    pub ui_bold: Option<Vec<u8>>,
    pub code_regular: Option<Vec<u8>>,
    pub code_bold: Option<Vec<u8>>,
    pub icon_outline_ttf: Option<Vec<u8>>,
    pub icon_filled_ttf: Option<Vec<u8>>,
}

static ICON_OVERLAY: OnceLock<RwLock<IconPackOverlay>> = OnceLock::new();
static ICON_PACK_REV: AtomicU64 = AtomicU64::new(0);
static FONT_PACK_REV: AtomicU64 = AtomicU64::new(0);

fn icon_overlay() -> &'static RwLock<IconPackOverlay> {
    ICON_OVERLAY.get_or_init(|| RwLock::new(IconPackOverlay::default()))
}

/// Monotonic revision bumped whenever the active icon pack overlay changes.
#[inline]
pub fn icon_pack_rev() -> u64 {
    ICON_PACK_REV.load(Ordering::Relaxed)
}

/// Monotonic revision bumped whenever runtime font overrides are applied.
#[inline]
pub fn font_pack_rev() -> u64 {
    FONT_PACK_REV.load(Ordering::Relaxed)
}

/// Replaces the active icon pack overlay and bumps [`icon_pack_rev`].
pub fn set_icon_overlay(overlay: IconPackOverlay) {
    *icon_overlay().write().unwrap() = overlay;
    ICON_PACK_REV.fetch_add(1, Ordering::Relaxed);
}

/// Bumps [`icon_pack_rev`] directly (for example when switching away from a
/// runtime Studio icon pack that has no `IconPackOverlay` entries).
pub fn bump_icon_pack_rev() {
    ICON_PACK_REV.fetch_add(1, Ordering::Relaxed);
}

/// Clears any active icon pack overlay back to bundled Tabler defaults.
pub fn clear_icon_overlay() {
    let mut guard = icon_overlay().write().unwrap();
    let was_non_empty = !guard.outline_codepoints.is_empty()
        || !guard.filled_codepoints.is_empty()
        || !guard.ui_glyphs.is_empty()
        || !guard.ui_images.is_empty();
    if was_non_empty {
        *guard = IconPackOverlay::default();
        ICON_PACK_REV.fetch_add(1, Ordering::Relaxed);
    }
}

fn table(text: &'static str) -> HashMap<&'static str, char> {
    text.lines()
        .filter_map(|l| {
            let (n, c) = l.split_once(' ')?;
            Some((n, char::from_u32(u32::from_str_radix(c, 16).ok()?)?))
        })
        .collect()
}

fn outline() -> &'static HashMap<&'static str, char> {
    static T: OnceLock<HashMap<&'static str, char>> = OnceLock::new();
    T.get_or_init(|| table(include_str!("../../../assets/tabler/codepoints.txt")))
}

fn filled() -> &'static HashMap<&'static str, char> {
    static T: OnceLock<HashMap<&'static str, char>> = OnceLock::new();
    T.get_or_init(|| table(include_str!("../../../assets/tabler/codepoints-filled.txt")))
}

/// rustudio's own drawn icons (not glyphs). `rs-model`: three coloured
/// shapes in a triangle (pink triangle on top, blue circle bottom left,
/// amber square bottom right), Roblox's colourful Model idea with
/// rustudio's own shapes.
const DRAWN: &[&str] = &["rs-model", "rs-virtual-controller", "rs-bee-animate"];

/// The Device Simulator's virtual controller: a gamepad outline with a gear
/// in a gap at its lower right (Tabler has no such icon; drawn on a
/// 12-unit grid, stroke 0.85, like the rest of the bar's icons).
fn paint_virtual_controller(p: &Painter, r: Rect, color: Color32) {
    use egui::{pos2, Pos2, Stroke};
    let n = r.width().min(r.height());
    let o = r.center() - egui::vec2(n, n) / 2.0;
    let at = |x: f32, y: f32| pos2(o.x + x / 12.0 * n, o.y + y / 12.0 * n);
    let stroke = Stroke::new((0.85 / 12.0 * n).max(1.0), color);
    let body: [(f32, f32); 15] = [
        (3.8, 2.1), (8.2, 2.1), (9.35, 2.5), (10.05, 3.85), (10.6, 7.75), (10.3, 8.7), (8.9, 8.8),
        (7.9, 7.9), (4.1, 7.9), (3.0, 8.8), (1.7, 8.7), (1.3, 7.75), (1.85, 3.85), (2.6, 2.5), (3.8, 2.1),
    ];
    let gear = (9.4, 9.0);
    let cut = 2.3;
    for w in body.windows(2) {
        // (the outline stops short of the gear's gap)
        let pts: Vec<Pos2> = (0..=8)
            .map(|i| {
                let t = i as f32 / 8.0;
                (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t)
            })
            .filter(|(x, y)| ((x - gear.0).powi(2) + (y - gear.1).powi(2)).sqrt() > cut)
            .map(|(x, y)| at(x, y))
            .collect();
        if pts.len() >= 2 {
            p.line(pts, stroke);
        }
    }
    p.line_segment([at(4.0, 4.2), at(4.0, 5.4)], stroke);
    p.line_segment([at(3.4, 4.8), at(4.6, 4.8)], stroke);
    p.circle_filled(at(7.5, 4.5), stroke.width * 0.6, color);
    p.circle_filled(at(8.4, 5.3), stroke.width * 0.6, color);
    let c = at(gear.0, gear.1);
    let u = n / 12.0;
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::TAU / 8.0;
        let d = egui::vec2(a.cos(), a.sin());
        p.line_segment([c + d * 0.9 * u, c + d * 1.6 * u], Stroke::new(0.7 * u, color));
    }
    p.circle_stroke(c, 0.85 * u, Stroke::new(0.6 * u, color));
}

fn paint_model(p: &Painter, r: Rect) {
    use egui::{pos2, Pos2, Shape, Stroke};
    let n = r.width().min(r.height());
    let o = r.center() - egui::vec2(n, n) / 2.0;
    let pad = n * 0.06;
    let c = (n - 2.0 * pad) / 2.0;
    let g = n * 0.10;
    let h = c - g / 2.0;
    let (x0, y0) = (o.x + pad, o.y + pad);
    let (x1, y1) = (x0 + c + g / 2.0, y0 + c + g / 2.0);
    let cx = o.x + n / 2.0;
    let rgb = Color32::from_rgb;
    let tri: Vec<Pos2> = vec![pos2(cx, y0), pos2(cx + h / 2.0, y0 + h), pos2(cx - h / 2.0, y0 + h)];
    p.add(Shape::convex_polygon(tri, rgb(255, 95, 150), Stroke::NONE));
    p.circle_filled(pos2(x0 + h / 2.0, y1 + h / 2.0), h / 2.0, rgb(80, 170, 255));
    p.rect_filled(
        Rect::from_min_size(pos2(x1, y1), egui::vec2(h, h)),
        egui::CornerRadius::same((h * 0.22).round() as u8),
        rgb(255, 184, 60),
    );
}

/// Clip Editor+ monogram, drawn on a 36×24 grid with a 12° forward slant.
fn paint_clip_editor_plus(p: &Painter, r: Rect, color: Color32) {
    use egui::{pos2, Shape, Stroke};
    let unit = (r.width() / 36.0).min(r.height() / 24.0);
    let origin = r.center() - egui::vec2(14.0, 7.0) * unit;
    let at = |x: f32, y: f32| {
        pos2(origin.x + (0.96 * x - 0.21256 * y) * unit, origin.y + y * unit)
    };
    let letter = Stroke::new(3.3 * unit, color);
    p.add(Shape::line(vec![
        at(10., 1.), at(5., 1.), at(1., 5.), at(1., 12.), at(2., 13.), at(10., 13.),
    ], letter));
    p.add(Shape::line(vec![at(22., 1.), at(13., 1.), at(13., 13.), at(22., 13.)], letter));
    p.line_segment([at(13., 7.), at(21., 7.)], letter);

    // Keep the accent legible on light toolbars and match disabled icon opacity.
    let accent = if color.to_srgba_unmultiplied()[0] > 150 {
        Color32::from_rgb(255, 123, 64)
    } else {
        Color32::from_rgb(204, 72, 15)
    };
    let plus = Stroke::new(2.55 * unit, accent.gamma_multiply(color.a() as f32 / 255.0));
    p.line_segment([at(25., 4.), at(32., 4.)], plus);
    p.line_segment([at(28.5, 0.5), at(28.5, 7.5)], plus);
}

/// Whether the active icon set (overlay + bundled Tabler) has an icon of that name.
pub fn has(name: &str) -> bool {
    if DRAWN.contains(&name) {
        return true;
    }
    if ICON_PACK_REV.load(Ordering::Relaxed) > 0 {
        let ov = icon_overlay().read().unwrap();
        if ov.ui_images.contains_key(name) {
            return true;
        }
        let custom_hit = match name.strip_suffix("-filled") {
            Some(n) => ov.filled_codepoints.contains_key(n),
            None => ov.outline_codepoints.contains_key(name),
        };
        if custom_hit {
            return true;
        }
    }
    match name.strip_suffix("-filled") {
        Some(n) => filled().contains_key(n),
        None => outline().contains_key(name),
    }
}

/// The glyph and font family for an icon name ("cube", "player-play-filled").
/// Checks any active Icon Pack custom font codepoints first, then falls back to Tabler.
pub fn glyph(name: &str) -> Option<(char, FontFamily)> {
    if ICON_PACK_REV.load(Ordering::Relaxed) > 0 {
        let ov = icon_overlay().read().unwrap();
        match name.strip_suffix("-filled") {
            Some(n) => {
                if let Some(&c) = ov.filled_codepoints.get(n) {
                    return Some((c, FontFamily::Name("addon-icon-filled".into())));
                }
            }
            None => {
                if let Some(&c) = ov.outline_codepoints.get(name) {
                    return Some((c, FontFamily::Name("addon-icon".into())));
                }
            }
        }
    }
    match name.strip_suffix("-filled") {
        Some(n) => filled()
            .get(n)
            .map(|c| (*c, FontFamily::Name("tabler-filled".into()))),
        None => outline()
            .get(name)
            .map(|c| (*c, FontFamily::Name("tabler".into()))),
    }
}

/// A bundled icon for use as button or label text.
pub fn text(name: &str, size: f32) -> egui::RichText {
    let (glyph, family) = glyph(name).expect("named Tabler icon");
    egui::RichText::new(glyph.to_string()).font(FontId::new(size, family))
}

/// Lazy-decodes and caches an addon bitmap icon texture keyed by `icon_pack_rev`.
pub fn paint_cached_bitmap(
    p: &Painter,
    r: Rect,
    cache_tag: &'static str,
    rev: u64,
    key: &str,
    bytes: &[u8],
) -> bool {
    paint_cached_bitmap_tinted(p, r, cache_tag, rev, key, bytes, Color32::WHITE)
}

/// Lazy-decodes and caches an addon bitmap icon texture keyed by `icon_pack_rev`,
/// painted with `tint`.
pub fn paint_cached_bitmap_tinted(
    p: &Painter,
    r: Rect,
    cache_tag: &'static str,
    rev: u64,
    key: &str,
    bytes: &[u8],
    tint: Color32,
) -> bool {
    let id = egui::Id::new((cache_tag, rev, key));
    let cached = p
        .ctx()
        .data_mut(|data| data.get_temp::<Option<egui::TextureHandle>>(id));
    let tex = match cached {
        Some(opt) => opt,
        None => {
            let loaded = image::load_from_memory(bytes).ok().map(|img| {
                let rgba = img.to_rgba8();
                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                p.ctx().load_texture(
                    format!("{cache_tag}:{rev}:{key}"),
                    color_img,
                    egui::TextureOptions::LINEAR,
                )
            });
            p.ctx()
                .data_mut(|data| data.insert_temp(id, loaded.clone()));
            loaded
        }
    };
    let Some(texture) = tex else {
        return false;
    };
    p.image(
        texture.id(),
        r,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        tint,
    );
    true
}

/// Lazy-decodes a horizontal square-cell sprite sheet (such as `ClassImages.PNG`,
/// where `cols = width / height`) once per `(cache_tag, rev, key)` and paints
/// cell `cell_index` with crisp pixel sampling and zero neighbor bleed.
pub fn paint_cached_atlas_cell(
    p: &Painter,
    r: Rect,
    cache_tag: &'static str,
    rev: u64,
    key: &str,
    bytes: &[u8],
    cell_index: u32,
) -> bool {
    let id = egui::Id::new((cache_tag, rev, key));
    let cached = p
        .ctx()
        .data_mut(|data| data.get_temp::<Option<(egui::TextureHandle, u32)>>(id));
    let tex = match cached {
        Some(opt) => opt,
        None => {
            let loaded = image::load_from_memory(bytes).ok().and_then(|img| {
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width(), rgba.height());
                if h == 0 || w < h {
                    return None;
                }
                let cols = (w / h).max(1);
                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    rgba.as_raw(),
                );
                let handle = p.ctx().load_texture(
                    format!("{cache_tag}:{rev}:{key}"),
                    color_img,
                    egui::TextureOptions::NEAREST,
                );
                Some((handle, cols))
            });
            p.ctx()
                .data_mut(|data| data.insert_temp(id, loaded.clone()));
            loaded
        }
    };
    let Some((texture, cols)) = tex else {
        return false;
    };
    if cell_index >= cols {
        return false;
    }
    let u0 = cell_index as f32 / cols as f32;
    let u1 = (cell_index + 1) as f32 / cols as f32;
    p.image(
        texture.id(),
        r,
        Rect::from_min_max(egui::pos2(u0, 0.0), egui::pos2(u1, 1.0)),
        Color32::WHITE,
    );
    true
}

/// Paints icon `name` centred in `r`, sized to fit.
pub fn paint(p: &Painter, r: Rect, name: &str, color: Color32) {
    let rev = ICON_PACK_REV.load(Ordering::Relaxed);
    let mut effective_name_owned: Option<String> = None;
    let mut effective_color = color;

    if rev > 0 {
        let (img_bytes, remap) = {
            let ov = icon_overlay().read().unwrap();
            (
                ov.ui_images.get(name).cloned(),
                ov.ui_glyphs.get(name).cloned(),
            )
        };
        if let Some(bytes) = img_bytes {
            if paint_cached_bitmap(p, r, "addon-ui-icon", rev, name, &bytes) {
                return;
            }
        }
        if let Some((glyph_ov, col_ov)) = remap {
            if let Some(g) = glyph_ov {
                effective_name_owned = Some(g);
            }
            if let Some(c) = col_ov {
                effective_color = c;
            }
        }
    }

    let eff_name = effective_name_owned.as_deref().unwrap_or(name);
    if eff_name == "rs-virtual-controller" {
        paint_virtual_controller(p, r, effective_color);
        return;
    }
    if eff_name == "rs-model" {
        // its own colours, whatever the caller's tint
        let _ = effective_color;
        paint_model(p, r);
        return;
    }
    if eff_name == "rs-bee-animate" {
        paint_clip_editor_plus(p, r, effective_color);
        return;
    }
    let resolved = if has(eff_name) { eff_name } else { "square" };
    let Some((c, family)) = glyph(resolved) else {
        return;
    };
    let size = r.width().min(r.height());
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        c.to_string(),
        FontId::new(size, family),
        effective_color,
    );
}

/// Fonts available even without Studio content or system fonts.
pub fn bundled_fonts() -> egui::FontDefinitions {
    let mut defs = egui::FontDefinitions::default();
    // Egui already embeds Hack for monospace. Reuse its arrows and symbols
    // when the proportional and emoji faces have no matching glyph.
    let symbols = defs.families[&FontFamily::Monospace][0].clone();
    defs.families.entry(FontFamily::Proportional).or_default().push(symbols);
    defs.font_data.insert(
        "tabler".into(),
        Arc::new(egui::FontData::from_static(OUTLINE)),
    );
    defs.font_data.insert(
        "tabler-filled".into(),
        Arc::new(egui::FontData::from_static(FILLED)),
    );
    defs.families
        .insert(FontFamily::Name("tabler".into()), vec!["tabler".into()]);
    defs.families.insert(
        FontFamily::Name("tabler-filled".into()),
        vec!["tabler-filled".into()],
    );
    // Custom addon icon font families default to falling back to Tabler.
    defs.families
        .insert(FontFamily::Name("addon-icon".into()), vec!["tabler".into()]);
    defs.families.insert(
        FontFamily::Name("addon-icon-filled".into()),
        vec!["tabler-filled".into()],
    );
    defs
}

/// Builds `FontDefinitions` with optional addon font/icon-font overrides
/// prepended ahead of Studio's Builder Sans / Builder Mono and fallback chains.
pub fn build_font_definitions(overrides: &FontPackOverrides) -> egui::FontDefinitions {
    let mut defs = bundled_fonts();

    // 1. Studio Builder Sans / Builder Mono base faces.
    for (key, file, family) in [
        ("builder-sans", "BuilderSans-Regular.otf", FontFamily::Proportional),
        ("builder-sans-bold", "BuilderSans-Bold.otf", FontFamily::Name("bold".into())),
        // (the in-game menu's buttons and tabs are Builder Sans Medium)
        ("builder-sans-medium", "BuilderSans-Medium.otf", FontFamily::Name("medium".into())),
    ] {
        if let Some(bytes) = rustudio_core::assets::read_studio_file(&format!("content/fonts/{file}")) {
            defs.font_data.insert(
                key.into(),
                Arc::new(egui::FontData::from_owned(bytes.as_ref().clone())),
            );
            let list = defs.families.entry(family).or_default();
            list.insert(0, key.into());
        }
    }
    for (key, file, family) in [
        ("builder-mono", "BuilderMono-Regular.otf", FontFamily::Monospace),
        ("builder-mono-bold", "BuilderMono-Bold.otf", FontFamily::Name("mono-bold".into())),
    ] {
        if let Some(bytes) = rustudio_core::assets::read_studio_file(&format!("content/fonts/{file}")) {
            defs.font_data.insert(
                key.into(),
                Arc::new(egui::FontData::from_owned(bytes.as_ref().clone())),
            );
            defs.families.entry(family).or_default().insert(0, key.into());
        }
    }

    // 2. Addon Font Pack overrides prepended at index 0 so Builder Sans / Builder Mono
    //    and egui defaults remain in the fallback chain (never turning missing glyphs into tofu).
    let mut prepend_font = |key: &str, bytes: &Option<Vec<u8>>, family: FontFamily| {
        if let Some(data) = bytes {
            if !data.is_empty() {
                defs.font_data.insert(
                    key.into(),
                    Arc::new(egui::FontData::from_owned(data.clone())),
                );
                defs.families.entry(family).or_default().insert(0, key.into());
            }
        }
    };
    prepend_font("addon-ui-regular", &overrides.ui_regular, FontFamily::Proportional);
    prepend_font("addon-ui-medium", &overrides.ui_medium, FontFamily::Name("medium".into()));
    prepend_font("addon-ui-bold", &overrides.ui_bold, FontFamily::Name("bold".into()));
    prepend_font("addon-code-regular", &overrides.code_regular, FontFamily::Monospace);
    prepend_font("addon-code-bold", &overrides.code_bold, FontFamily::Name("mono-bold".into()));

    // Custom icon fonts prepend ahead of bundled Tabler inside `addon-icon*` families.
    prepend_font("addon-icon-ttf", &overrides.icon_outline_ttf, FontFamily::Name("addon-icon".into()));
    prepend_font(
        "addon-icon-filled-ttf",
        &overrides.icon_filled_ttf,
        FontFamily::Name("addon-icon-filled".into()),
    );

    // 3. Symbols and scripts the faces lack (emoji, Arabic, CJK, Thai, ...):
    //    the same shared fallback fonts as game fonts get. Monospace needs
    //    them too — the Script Editor draws Thai (and every other script the
    //    code font lacks) through this chain.
    for (i, bytes) in crate::gui::fallback_fonts().iter().enumerate() {
        let key = format!("rbx:fallback{i}");
        defs.font_data
            .insert(key.clone(), Arc::new(crate::gui::fallback_font_data(bytes)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            defs.families.entry(family).or_default().push(key.clone());
        }
    }

    // 4. Monospace bold falls back to the full monospace regular chain
    //    (including the script fallbacks above).
    let mono = defs.families[&FontFamily::Monospace].clone();
    defs.families
        .entry(FontFamily::Name("mono-bold".into()))
        .or_default()
        .extend(mono);

    // 5. Bold and medium fall back to the full proportional chain (including fallbacks).
    let prop = defs.families[&FontFamily::Proportional].clone();
    defs.families
        .entry(FontFamily::Name("bold".into()))
        .or_default()
        .extend(prop.clone());
    defs.families
        .entry(FontFamily::Name("medium".into()))
        .or_default()
        .extend(prop);

    defs
}

/// Adds the icon fonts, Studio's Builder Sans/Mono, and any active addon font overrides to egui.
pub fn install_with_overrides(ctx: &egui::Context, overrides: &FontPackOverrides) {
    let defs = build_font_definitions(overrides);
    ctx.set_fonts(defs);
    crate::gui::text_fonts_reset();
    FONT_PACK_REV.fetch_add(1, Ordering::Relaxed);
}

/// Adds the icon fonts and Studio's Builder Sans to egui with no addon overrides.
pub fn install(ctx: &egui::Context) {
    install_with_overrides(ctx, &FontPackOverrides::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_overrides_prepend_and_preserve_fallbacks() {
        let overrides = FontPackOverrides {
            ui_regular: Some(OUTLINE.to_vec()),
            code_regular: Some(FILLED.to_vec()),
            icon_outline_ttf: Some(OUTLINE.to_vec()),
            ..Default::default()
        };
        let defs = build_font_definitions(&overrides);
        let prop = &defs.families[&FontFamily::Proportional];
        assert_eq!(prop[0], "addon-ui-regular");
        assert!(prop.len() > 1, "fallback fonts must remain appended after addon font");

        let mono = &defs.families[&FontFamily::Monospace];
        assert_eq!(mono[0], "addon-code-regular");
        assert!(mono.len() > 1, "bundled monospace fallback must remain");

        let icon = &defs.families[&FontFamily::Name("addon-icon".into())];
        assert_eq!(icon[0], "addon-icon-ttf");
        assert_eq!(icon.last().map(String::as_str), Some("tabler"));
    }

    /// Thai in the Script Editor (Monospace) must reach Studio's Noto Sans Thai
    /// fallback like every other UI family, instead of drawing the replacement
    /// glyph for each character.
    #[test]
    fn monospace_falls_back_to_thai_script_font() {
        let ctx = egui::Context::default();
        ctx.set_fonts(build_font_definitions(&FontPackOverrides::default()));
        // Bases, above/below vowels and tone marks, the way a Thai comment
        // in a script arrives in one string.
        let sample = "ภาษาไทย: น้ำฝนกำลังตกหนัก";
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for family in [FontFamily::Monospace, FontFamily::Name("mono-bold".into())] {
                let id = FontId::new(24.0, family.clone());
                assert!(
                    ui.ctx().fonts_mut(|f| f.has_glyphs(&id, sample)),
                    "{family:?} cannot render {sample:?}"
                );
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn proportional_and_monospace_fall_back_to_cjk_font() {
        let has_studio_cjk = rustudio_core::default_scripts::studio_dir()
            .map(|s| s.join("PlatformContent/pc/fonts/NotoSansCJKjp-Regular.otf").is_file())
            .unwrap_or(false);
        let has_sys_cjk = rustudio_core::platform::cjk_fallback_font_file().is_some();
        if !has_studio_cjk && !has_sys_cjk {
            return;
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(build_font_definitions(&FontPackOverrides::default()));
        // Chinese group name sample (constructed from codepoints so tests/ui_glyphs.rs
        // does not require CJK glyphs in the bundled Latin UI font).
        let sample: String = [0x4E2Du32, 0x6587, 0x6D4B, 0x8BD5, 0x7FA4, 0x7EC4]
            .into_iter()
            .filter_map(char::from_u32)
            .collect();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                let id = FontId::new(20.0, family.clone());
                assert!(
                    ui.ctx().fonts_mut(|f| f.has_glyphs(&id, &sample)),
                    "{family:?} cannot render CJK sample"
                );
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn icon_overlay_custom_codepoints_fall_back_to_tabler() {
        let rev0 = icon_pack_rev();
        let custom_cp = char::from_u32(0xea99).unwrap();
        let mut ov = IconPackOverlay::default();
        ov.outline_codepoints.insert("custom-star".into(), custom_cp);
        set_icon_overlay(ov);
        assert!(icon_pack_rev() > rev0);
        assert!(has("custom-star"));
        assert_eq!(
            glyph("custom-star"),
            Some((custom_cp, FontFamily::Name("addon-icon".into())))
        );
        // Unmapped Tabler icon still resolves cleanly.
        assert!(has("cube"));
        let (_, fam) = glyph("cube").unwrap();
        assert_eq!(fam, FontFamily::Name("tabler".into()));

        clear_icon_overlay();
        assert!(!has("custom-star"));
    }
}
