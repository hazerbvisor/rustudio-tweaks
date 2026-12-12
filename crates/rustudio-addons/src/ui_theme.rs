//! Declarative UI theme TOML schema, hex color parsing and base-appearance fallback.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Non-premultiplied sRGBA color (`[r, g, b, a]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b, 255])
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }

    pub const fn to_array(self) -> [u8; 4] {
        self.0
    }

    /// Converts RGB channels to `[0.0..=1.0; 3]` floats (for Roblox `Color3`).
    pub fn to_rgb_f32(self) -> [f32; 3] {
        [
            self.0[0] as f32 / 255.0,
            self.0[1] as f32 / 255.0,
            self.0[2] as f32 / 255.0,
        ]
    }

    /// Parses `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` (leading `#` optional).
    pub fn parse_hex(raw: &str) -> Result<Self, String> {
        let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
        let hex_byte = |pair: &str| -> Result<u8, String> {
            u8::from_str_radix(pair, 16).map_err(|_| format!("invalid hex color {raw:?}"))
        };
        let expand_nibble = |ch: &str| -> Result<u8, String> {
            let n = u8::from_str_radix(ch, 16).map_err(|_| format!("invalid hex color {raw:?}"))?;
            Ok((n << 4) | n)
        };
        match s.len() {
            3 => Ok(Self([
                expand_nibble(&s[0..1])?,
                expand_nibble(&s[1..2])?,
                expand_nibble(&s[2..3])?,
                255,
            ])),
            4 => Ok(Self([
                expand_nibble(&s[0..1])?,
                expand_nibble(&s[1..2])?,
                expand_nibble(&s[2..3])?,
                expand_nibble(&s[3..4])?,
            ])),
            6 => Ok(Self([
                hex_byte(&s[0..2])?,
                hex_byte(&s[2..4])?,
                hex_byte(&s[4..6])?,
                255,
            ])),
            8 => Ok(Self([
                hex_byte(&s[0..2])?,
                hex_byte(&s[2..4])?,
                hex_byte(&s[4..6])?,
                hex_byte(&s[6..8])?,
            ])),
            _ => Err(format!(
                "invalid hex color {raw:?}: expected #RGB, #RGBA, #RRGGBB or #RRGGBBAA"
            )),
        }
    }

    pub fn to_hex(self) -> String {
        let [r, g, b, a] = self.0;
        if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }
}

/// Base light/dark appearance a UI theme builds on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    Dark,
    Light,
}

impl Appearance {
    pub const fn label(self) -> &'static str {
        match self {
            Appearance::Dark => "Dark",
            Appearance::Light => "Light",
        }
    }
}

/// Resolved UI theme ready to apply to `rustudio-engine::theme`.
#[derive(Clone, Debug, PartialEq)]
pub struct UiTheme {
    pub id: String,
    pub name: String,
    pub appearance: Appearance,
    pub bg: Rgba,
    pub panel: Rgba,
    pub panel_alt: Rgba,
    pub panel_dark: Rgba,
    pub menu_bar: Rgba,
    pub active_tab: Rgba,
    pub divider: Rgba,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub accent: Rgba,
    pub select: Rgba,
    pub select_bg: Rgba,
    pub hover_bg: Rgba,
    pub hover_3d: Rgba,
    pub faint_bg: Rgba,
    pub info: Rgba,
    pub warn: Rgba,
    pub error: Rgba,
    pub success: Rgba,
    pub selection_text: Rgba,
    pub on_accent: Rgba,
    pub device_bar_bg: Rgba,
    pub device_pill_bg: Rgba,
    pub device_pill_open_bg: Rgba,
    pub device_frame_body: Rgba,
    pub device_frame_body_grey: Rgba,
    pub device_side_button: Rgba,
    pub device_bezel_feature: Rgba,
    pub device_chip_bg: Rgba,
    pub toast_bg: Rgba,
    pub toast_text: Rgba,
    pub toast_action: Rgba,
    pub toast_border: Rgba,
    pub corner_radius_window: u8,
    pub corner_radius_widget: u8,
    pub item_spacing: [f32; 2],
    pub button_padding: [f32; 2],
    pub tab_bar_height: f32,
    pub dock_separator_width: f32,
    /// Optional per-`StudioStyleGuideColor` overrides `[Default, Selected, Pressed, Disabled, Hover]`.
    pub studio_style_guide: HashMap<String, [Rgba; 5]>,
}

impl UiTheme {
    /// Exact default Studio Dark palette used as fallback for dark themes.
    pub fn base_dark() -> Self {
        Self {
            id: "rustudio.studio-dark".into(),
            name: "Studio Dark".into(),
            appearance: Appearance::Dark,
            bg: Rgba::rgb(25, 26, 31),
            panel: Rgba::rgb(25, 26, 31),
            panel_alt: Rgba::rgb(44, 45, 51),
            panel_dark: Rgba::rgb(32, 34, 39),
            menu_bar: Rgba::rgb(18, 18, 21),
            active_tab: Rgba::rgb(51, 52, 58),
            divider: Rgba::rgb(53, 55, 65),
            text: Rgba::rgb(247, 247, 248),
            text_dim: Rgba::rgb(165, 167, 174),
            accent: Rgba::rgb(51, 95, 255),
            select: Rgba::rgb(25, 153, 255),
            select_bg: Rgba::rgb(38, 62, 120),
            hover_bg: Rgba::rgb(44, 45, 51),
            hover_3d: Rgba::rgb(179, 230, 255),
            faint_bg: Rgba::rgb(30, 31, 37),
            info: Rgba::rgb(143, 180, 255),
            warn: Rgba::rgb(240, 200, 90),
            error: Rgba::rgb(240, 96, 86),
            success: Rgba::rgb(78, 201, 120),
            selection_text: Rgba::rgb(255, 255, 255),
            on_accent: Rgba::rgb(255, 255, 255),
            device_bar_bg: Rgba::rgb(19, 18, 21),
            device_pill_bg: Rgba::rgb(40, 42, 47),
            device_pill_open_bg: Rgba::rgb(237, 238, 241),
            device_frame_body: Rgba::rgb(0, 0, 0),
            device_frame_body_grey: Rgba::rgb(11, 11, 11),
            device_side_button: Rgba::rgb(42, 42, 42),
            device_bezel_feature: Rgba::rgb(30, 30, 30),
            device_chip_bg: Rgba::rgb(44, 46, 52),
            toast_bg: Rgba::rgb(25, 26, 31),
            toast_text: Rgba::rgb(247, 247, 248),
            toast_action: Rgba::rgb(25, 153, 255),
            toast_border: Rgba::rgb(53, 55, 65),
            corner_radius_window: 3,
            corner_radius_widget: 2,
            item_spacing: [6.0, 4.0],
            button_padding: [6.0, 2.0],
            tab_bar_height: 24.0,
            dock_separator_width: 2.0,
            studio_style_guide: HashMap::new(),
        }
    }

    /// Crisp Studio Light palette used as fallback for light themes.
    pub fn base_light() -> Self {
        Self {
            id: "rustudio.studio-light".into(),
            name: "Studio Light".into(),
            appearance: Appearance::Light,
            bg: Rgba::rgb(244, 245, 247),
            panel: Rgba::rgb(255, 255, 255),
            panel_alt: Rgba::rgb(236, 238, 242),
            panel_dark: Rgba::rgb(233, 236, 240),
            menu_bar: Rgba::rgb(242, 243, 246),
            active_tab: Rgba::rgb(220, 227, 240),
            divider: Rgba::rgb(207, 212, 220),
            text: Rgba::rgb(27, 29, 34),
            text_dim: Rgba::rgb(92, 98, 112),
            accent: Rgba::rgb(29, 91, 255),
            select: Rgba::rgb(0, 116, 232),
            select_bg: Rgba::rgb(204, 226, 255),
            hover_bg: Rgba::rgb(228, 232, 240),
            hover_3d: Rgba::rgb(56, 163, 255),
            faint_bg: Rgba::rgb(247, 248, 250),
            info: Rgba::rgb(29, 91, 255),
            warn: Rgba::rgb(181, 116, 0),
            error: Rgba::rgb(204, 43, 43),
            success: Rgba::rgb(29, 138, 70),
            selection_text: Rgba::rgb(255, 255, 255),
            on_accent: Rgba::rgb(255, 255, 255),
            device_bar_bg: Rgba::rgb(228, 230, 235),
            device_pill_bg: Rgba::rgb(213, 216, 224),
            device_pill_open_bg: Rgba::rgb(255, 255, 255),
            device_frame_body: Rgba::rgb(0, 0, 0),
            device_frame_body_grey: Rgba::rgb(22, 22, 24),
            device_side_button: Rgba::rgb(46, 46, 48),
            device_bezel_feature: Rgba::rgb(30, 30, 30),
            device_chip_bg: Rgba::rgb(216, 220, 228),
            toast_bg: Rgba::rgb(255, 255, 255),
            toast_text: Rgba::rgb(27, 29, 34),
            toast_action: Rgba::rgb(29, 91, 255),
            toast_border: Rgba::rgb(207, 212, 220),
            corner_radius_window: 3,
            corner_radius_widget: 2,
            item_spacing: [6.0, 4.0],
            button_padding: [6.0, 2.0],
            tab_bar_height: 24.0,
            dock_separator_width: 2.0,
            studio_style_guide: HashMap::new(),
        }
    }

    /// Returns the base palette for the given appearance.
    pub fn base_for(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => Self::base_dark(),
            Appearance::Light => Self::base_light(),
        }
    }

    /// Parses a UI theme TOML document, falling back onto `base_for(appearance)`
    /// for any omitted tokens. Returns `(theme, warnings)` where `warnings`
    /// captures non-fatal invalid color/metric values that fell back to base.
    pub fn parse_toml(
        src: &str,
        fallback_id: &str,
        fallback_name: &str,
    ) -> Result<(Self, Vec<String>), String> {
        let raw: RawUiThemeFile =
            toml::from_str(src).map_err(|e| format!("invalid UI theme TOML: {e}"))?;
        let appearance = raw.appearance.unwrap_or(Appearance::Dark);
        let mut theme = Self::base_for(appearance);
        theme.id = raw
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_id.to_string());
        theme.name = raw
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_name.to_string());

        let mut warnings = Vec::new();
        let mut apply_color = |field: &str, raw_val: &Option<String>, dst: &mut Rgba| {
            if let Some(s) = raw_val {
                match Rgba::parse_hex(s) {
                    Ok(c) => *dst = c,
                    Err(e) => warnings.push(format!("colors.{field}: {e} (using base fallback)")),
                }
            }
        };

        let c = &raw.colors;
        apply_color("bg", &c.bg, &mut theme.bg);
        apply_color("panel", &c.panel, &mut theme.panel);
        apply_color("panel_alt", &c.panel_alt, &mut theme.panel_alt);
        apply_color("panel_dark", &c.panel_dark, &mut theme.panel_dark);
        apply_color("menu_bar", &c.menu_bar, &mut theme.menu_bar);
        apply_color("active_tab", &c.active_tab, &mut theme.active_tab);
        apply_color("divider", &c.divider, &mut theme.divider);
        apply_color("text", &c.text, &mut theme.text);
        apply_color("text_dim", &c.text_dim, &mut theme.text_dim);
        apply_color("accent", &c.accent, &mut theme.accent);
        apply_color("select", &c.select, &mut theme.select);
        apply_color("select_bg", &c.select_bg, &mut theme.select_bg);
        apply_color("hover_bg", &c.hover_bg, &mut theme.hover_bg);
        apply_color("hover_3d", &c.hover_3d, &mut theme.hover_3d);
        apply_color("faint_bg", &c.faint_bg, &mut theme.faint_bg);
        apply_color("info", &c.info, &mut theme.info);
        apply_color("warn", &c.warn, &mut theme.warn);
        apply_color("error", &c.error, &mut theme.error);
        apply_color("success", &c.success, &mut theme.success);
        apply_color("selection_text", &c.selection_text, &mut theme.selection_text);
        apply_color("on_accent", &c.on_accent, &mut theme.on_accent);
        apply_color("device_bar_bg", &c.device_bar_bg, &mut theme.device_bar_bg);
        apply_color("device_pill_bg", &c.device_pill_bg, &mut theme.device_pill_bg);
        apply_color(
            "device_pill_open_bg",
            &c.device_pill_open_bg,
            &mut theme.device_pill_open_bg,
        );
        apply_color(
            "device_frame_body",
            &c.device_frame_body,
            &mut theme.device_frame_body,
        );
        apply_color(
            "device_frame_body_grey",
            &c.device_frame_body_grey,
            &mut theme.device_frame_body_grey,
        );
        apply_color(
            "device_side_button",
            &c.device_side_button,
            &mut theme.device_side_button,
        );
        apply_color(
            "device_bezel_feature",
            &c.device_bezel_feature,
            &mut theme.device_bezel_feature,
        );
        apply_color("device_chip_bg", &c.device_chip_bg, &mut theme.device_chip_bg);

        // Derive floating toast defaults from the theme's own surface, text,
        // border, and highest-contrast interactive color unless overridden.
        theme.toast_bg = theme.panel;
        theme.toast_text = theme.text;
        theme.toast_border = theme.divider;
        apply_color("toast_bg", &c.toast_bg, &mut theme.toast_bg);
        apply_color("toast_text", &c.toast_text, &mut theme.toast_text);
        apply_color("toast_border", &c.toast_border, &mut theme.toast_border);
        theme.toast_action = pick_higher_contrast(theme.toast_bg, theme.select, theme.accent);
        apply_color("toast_action", &c.toast_action, &mut theme.toast_action);

        let m = &raw.metrics;
        if let Some(r) = m.corner_radius_window {
            theme.corner_radius_window = r.min(24);
        }
        if let Some(r) = m.corner_radius_widget {
            theme.corner_radius_widget = r.min(16);
        }
        if let Some([x, y]) = m.item_spacing {
            if x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 {
                theme.item_spacing = [x.clamp(0.0, 24.0), y.clamp(0.0, 24.0)];
            } else {
                warnings.push("metrics.item_spacing: invalid value (using base fallback)".into());
            }
        }
        if let Some([x, y]) = m.button_padding {
            if x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0 {
                theme.button_padding = [x.clamp(0.0, 24.0), y.clamp(0.0, 24.0)];
            } else {
                warnings.push("metrics.button_padding: invalid value (using base fallback)".into());
            }
        }
        if let Some(h) = m.tab_bar_height {
            if h.is_finite() && (16.0..=48.0).contains(&h) {
                theme.tab_bar_height = h;
            } else {
                warnings.push(format!(
                    "metrics.tab_bar_height: {h} out of range 16..=48 (using base fallback)"
                ));
            }
        }
        if let Some(w) = m.dock_separator_width {
            if w.is_finite() && (1.0..=8.0).contains(&w) {
                theme.dock_separator_width = w;
            } else {
                warnings.push(format!(
                    "metrics.dock_separator_width: {w} out of range 1..=8 (using base fallback)"
                ));
            }
        }

        for (color_name, row) in &raw.studio_style_guide {
            if row.is_empty() || row.len() > 5 {
                warnings.push(format!(
                    "studio_style_guide.{color_name}: expected 1..=5 hex colors, got {}",
                    row.len()
                ));
                continue;
            }
            let mut parsed = [Rgba::rgb(0, 0, 0); 5];
            let mut ok = true;
            for (i, s) in row.iter().enumerate() {
                match Rgba::parse_hex(s) {
                    Ok(c) => parsed[i] = c,
                    Err(e) => {
                        warnings.push(format!("studio_style_guide.{color_name}[{i}]: {e}"));
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                for i in row.len()..5 {
                    parsed[i] = parsed[0];
                }
                theme.studio_style_guide.insert(color_name.clone(), parsed);
            }
        }

        Ok((theme, warnings))
    }

    /// Serializes this UI theme into a clean, human-readable TOML document
    /// compatible with [`UiTheme::parse_toml`].
    pub fn to_toml(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::with_capacity(1400);
        let appearance = match self.appearance {
            Appearance::Dark => "dark",
            Appearance::Light => "light",
        };
        let _ = writeln!(out, "id = {}", toml_quote(&self.id));
        let _ = writeln!(out, "name = {}", toml_quote(&self.name));
        let _ = writeln!(out, "appearance = \"{appearance}\"");
        let _ = writeln!(out);
        let _ = writeln!(out, "[colors]");
        let colors: [(&str, Rgba); 33] = [
            ("bg", self.bg),
            ("panel", self.panel),
            ("panel_alt", self.panel_alt),
            ("panel_dark", self.panel_dark),
            ("menu_bar", self.menu_bar),
            ("active_tab", self.active_tab),
            ("divider", self.divider),
            ("text", self.text),
            ("text_dim", self.text_dim),
            ("accent", self.accent),
            ("select", self.select),
            ("select_bg", self.select_bg),
            ("hover_bg", self.hover_bg),
            ("hover_3d", self.hover_3d),
            ("faint_bg", self.faint_bg),
            ("info", self.info),
            ("warn", self.warn),
            ("error", self.error),
            ("success", self.success),
            ("selection_text", self.selection_text),
            ("on_accent", self.on_accent),
            ("device_bar_bg", self.device_bar_bg),
            ("device_pill_bg", self.device_pill_bg),
            ("device_pill_open_bg", self.device_pill_open_bg),
            ("device_frame_body", self.device_frame_body),
            ("device_frame_body_grey", self.device_frame_body_grey),
            ("device_side_button", self.device_side_button),
            ("device_bezel_feature", self.device_bezel_feature),
            ("device_chip_bg", self.device_chip_bg),
            ("toast_bg", self.toast_bg),
            ("toast_text", self.toast_text),
            ("toast_action", self.toast_action),
            ("toast_border", self.toast_border),
        ];
        for (k, c) in colors {
            let _ = writeln!(out, "{k} = \"{}\"", c.to_hex());
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "[metrics]");
        let _ = writeln!(out, "corner_radius_window = {}", self.corner_radius_window);
        let _ = writeln!(out, "corner_radius_widget = {}", self.corner_radius_widget);
        let _ = writeln!(
            out,
            "item_spacing = [{:.1}, {:.1}]",
            self.item_spacing[0], self.item_spacing[1]
        );
        let _ = writeln!(
            out,
            "button_padding = [{:.1}, {:.1}]",
            self.button_padding[0], self.button_padding[1]
        );
        let _ = writeln!(out, "tab_bar_height = {:.1}", self.tab_bar_height);
        let _ = writeln!(
            out,
            "dock_separator_width = {:.1}",
            self.dock_separator_width
        );

        if !self.studio_style_guide.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "[studio_style_guide]");
            let mut keys: Vec<&String> = self.studio_style_guide.keys().collect();
            keys.sort();
            for key in keys {
                let row = &self.studio_style_guide[key];
                let items: Vec<String> = row.iter().map(|c| format!("\"{}\"", c.to_hex())).collect();
                let _ = writeln!(out, "{} = [{}]", toml_key(key), items.join(", "));
            }
        }
        out
    }
}

fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_key(k: &str) -> String {
    if !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        k.to_string()
    } else {
        toml_quote(k)
    }
}

/// Converts an arbitrary user-entered theme name into a valid custom addon ID
/// of the form `"custom.<slug>"` (guaranteed to satisfy `validate_addon_id`).
pub fn slugify_custom_theme_id(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        slug.push_str("theme");
    }
    // Prefix is "custom." (7 bytes); keep total length well under 128.
    slug.truncate(80);
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        slug.push_str("theme");
    }
    format!("custom.{slug}")
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawUiThemeFile {
    id: Option<String>,
    name: Option<String>,
    appearance: Option<Appearance>,
    colors: RawColors,
    metrics: RawMetrics,
    studio_style_guide: HashMap<String, Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawColors {
    bg: Option<String>,
    panel: Option<String>,
    panel_alt: Option<String>,
    panel_dark: Option<String>,
    menu_bar: Option<String>,
    active_tab: Option<String>,
    divider: Option<String>,
    text: Option<String>,
    text_dim: Option<String>,
    accent: Option<String>,
    select: Option<String>,
    select_bg: Option<String>,
    hover_bg: Option<String>,
    hover_3d: Option<String>,
    faint_bg: Option<String>,
    info: Option<String>,
    warn: Option<String>,
    error: Option<String>,
    success: Option<String>,
    selection_text: Option<String>,
    on_accent: Option<String>,
    device_bar_bg: Option<String>,
    device_pill_bg: Option<String>,
    device_pill_open_bg: Option<String>,
    device_frame_body: Option<String>,
    device_frame_body_grey: Option<String>,
    device_side_button: Option<String>,
    device_bezel_feature: Option<String>,
    device_chip_bg: Option<String>,
    toast_bg: Option<String>,
    toast_text: Option<String>,
    toast_action: Option<String>,
    toast_border: Option<String>,
}

fn relative_luminance(c: Rgba) -> f32 {
    let [r, g, b, _] = c.to_array();
    let lin = |ch: u8| {
        let s = ch as f32 / 255.0;
        if s <= 0.039_28 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

pub fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn pick_higher_contrast(bg: Rgba, primary: Rgba, fallback: Rgba) -> Rgba {
    if contrast_ratio(fallback, bg) > contrast_ratio(primary, bg) {
        fallback
    } else {
        primary
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawMetrics {
    corner_radius_window: Option<u8>,
    corner_radius_widget: Option<u8>,
    item_spacing: Option<[f32; 2]>,
    button_padding: Option<[f32; 2]>,
    tab_bar_height: Option<f32>,
    dock_separator_width: Option<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing_formats() {
        assert_eq!(Rgba::parse_hex("#191a1f").unwrap(), Rgba::rgb(25, 26, 31));
        assert_eq!(Rgba::parse_hex("fff").unwrap(), Rgba::rgb(255, 255, 255));
        assert_eq!(Rgba::parse_hex("#0f8c").unwrap(), Rgba::rgba(0, 255, 136, 204));
        assert_eq!(
            Rgba::parse_hex("#11223344").unwrap(),
            Rgba::rgba(0x11, 0x22, 0x33, 0x44)
        );
        assert!(Rgba::parse_hex("#zzzzzz").is_err());
        assert!(Rgba::parse_hex("#12").is_err());
    }

    #[test]
    fn partial_theme_falls_back_onto_appearance_base() {
        let src = r##"
name = "My Light"
appearance = "light"

[colors]
accent = "#ff00aa"
bg = "not-a-color"

[studio_style_guide]
MainBackground = ["#ffffff", "#eeeeee"]
"##;
        let (t, warnings) = UiTheme::parse_toml(src, "me.light", "Fallback").unwrap();
        assert_eq!(t.id, "me.light");
        assert_eq!(t.name, "My Light");
        assert_eq!(t.appearance, Appearance::Light);
        assert_eq!(t.accent, Rgba::rgb(255, 0, 170));
        assert_eq!(t.bg, UiTheme::base_light().bg);
        assert_eq!(t.panel, UiTheme::base_light().panel);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("colors.bg"));
        let ssg = t.studio_style_guide.get("MainBackground").unwrap();
        assert_eq!(ssg[0], Rgba::rgb(255, 255, 255));
        assert_eq!(ssg[1], Rgba::rgb(238, 238, 238));
        assert_eq!(ssg[2], Rgba::rgb(255, 255, 255));
    }

    #[test]
    fn to_toml_round_trips_all_fields() {
        let mut original = UiTheme::base_dark();
        original.id = "custom.ocean-night".into();
        original.name = "Ocean \"Night\"".into();
        original.accent = Rgba::rgb(0x22, 0xaa, 0xff);
        original.corner_radius_window = 6;
        original.corner_radius_widget = 4;
        original.item_spacing = [8.0, 5.0];
        original.button_padding = [9.0, 3.0];
        original.tab_bar_height = 28.0;
        original.dock_separator_width = 3.0;
        original.studio_style_guide.insert(
            "MainBackground".into(),
            [
                Rgba::rgb(10, 20, 30),
                Rgba::rgb(11, 21, 31),
                Rgba::rgb(12, 22, 32),
                Rgba::rgb(13, 23, 33),
                Rgba::rgb(14, 24, 34),
            ],
        );

        let toml_src = original.to_toml();
        let (parsed, warnings) = UiTheme::parse_toml(&toml_src, "fallback", "Fallback").unwrap();
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(parsed, original);
    }

    #[test]
    fn slugify_custom_theme_id_produces_valid_ids() {
        for (input, expected) in [
            ("My Midnight Blue", "custom.my-midnight-blue"),
            ("  Rose & Gold!!  ", "custom.rose-gold"),
            ("", "custom.theme"),
            ("!!!", "custom.theme"),
            ("123 Neon", "custom.123-neon"),
        ] {
            let id = slugify_custom_theme_id(input);
            assert_eq!(id, expected);
            crate::manifest::validate_addon_id(&id).unwrap();
        }
    }
}
