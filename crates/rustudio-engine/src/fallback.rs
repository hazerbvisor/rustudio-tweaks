//! Offline script faces and a lazy, verified CJK fallback for native hosts.
macro_rules! bundled {
    ($($name:literal),* $(,)?) => {
        pub(crate) const BUNDLED: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../../../assets/fallback/", $name)))),*
        ];
    }
}

bundled!(
    "TwemojiMozilla.ttf",
    "Arimo-Regular.ttf",
    "NotoNaskhArabicUI-Regular.ttf",
    "NotoSansBengaliUI-Regular.ttf",
    "NotoSansDevanagariUI-Regular.ttf",
    "NotoSansGeorgian-Regular.ttf",
    "NotoSansKhmerUI-Regular.ttf",
    "NotoSansMyanmarUI-Regular.ttf",
    "NotoSansSinhalaUI-Regular.ttf",
    "NotoSansThaiUI-Regular.ttf",
);

// Keep the notices accessible even in single-binary distributions.
pub const FONT_NOTICES: &str = concat!(
    include_str!("../../../assets/fallback/NOTICE.txt"),
    include_str!("../../../assets/fallback/OFL.txt"),
    include_str!("../../../assets/fallback/Twemoji-LICENSE.md"),
);

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, Ordering},
            Mutex, OnceLock,
        },
        time::{Duration, Instant},
    };

    const URL: &str = "https://raw.githubusercontent.com/notofonts/noto-cjk/Sans2.004/Sans/OTF/Japanese/NotoSansCJKjp-Regular.otf";
    const SIZE: usize = 16_467_736;
    const HASH: &str = "68a3fc98800b2a27b371f2fb79991daf3633bd89309d4ffaa6946fd587f375b5";
    pub(super) static FONT: OnceLock<Vec<u8>> = OnceLock::new();
    static LAST_TRY: Mutex<Option<Instant>> = Mutex::new(None);
    static REFRESH: AtomicBool = AtomicBool::new(false);

    fn path() -> PathBuf {
        rustudio_core::assets::cache_dir().join("fonts/NotoSansCJKjp-2.004.otf")
    }

    fn valid(bytes: &[u8]) -> bool {
        bytes.len() == SIZE && format!("{:x}", Sha256::digest(bytes)) == HASH
    }

    pub(super) fn cached() -> Option<&'static [u8]> {
        if FONT.get().is_none() {
            let path = path();
            if fs::metadata(&path).ok()?.len() != SIZE as u64 {
                return None;
            }
            let bytes = fs::read(path).ok()?;
            if !valid(&bytes) {
                return None;
            }
            let _ = FONT.set(bytes);
        }
        FONT.get().map(Vec::as_slice)
    }

    fn fetch() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        let bytes = agent
            .get(URL)
            .call()?
            .body_mut()
            .with_config()
            .limit(SIZE as u64 + 1)
            .read_to_vec()?;
        if !valid(&bytes) {
            return Err("unexpected CJK font checksum".into());
        }
        let path = path();
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        if let Err(err) = fs::create_dir_all(path.parent().unwrap())
            .and_then(|_| fs::write(&tmp, &bytes))
            .and_then(|_| fs::rename(&tmp, &path))
        {
            let _ = fs::remove_file(tmp);
            eprintln!("Could not cache CJK font: {err}");
        }
        Ok(bytes)
    }

    pub(super) fn poll(ctx: &egui::Context) -> bool {
        if REFRESH.swap(false, Ordering::AcqRel) {
            return true;
        }
        if !egui::epaint::text::take_missing_cjk() || FONT.get().is_some() {
            return false;
        }
        // Suppress duplicate requests while downloading or during a network outage.
        let mut last = LAST_TRY.lock().unwrap();
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(120)) {
            return false;
        }
        *last = Some(Instant::now());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // A partial system font may satisfy fontconfig while lacking the requested glyph.
            if cached().is_none() {
                if rustudio_core::assets::offline() {
                    return;
                }
                match fetch() {
                    Ok(bytes) => {
                        let _ = FONT.set(bytes);
                    }
                    Err(err) => {
                        eprintln!("Could not download CJK font: {err}");
                        return;
                    }
                }
            }
            REFRESH.store(true, Ordering::Release);
            ctx.request_repaint();
        });
        false
    }
}

pub(crate) fn loaded_cjk() -> Option<&'static [u8]> {
    #[cfg(not(target_arch = "wasm32"))]
    return native::FONT.get().map(Vec::as_slice);
    #[cfg(target_arch = "wasm32")]
    None
}

pub(crate) fn cached_cjk() -> Option<&'static [u8]> {
    #[cfg(not(target_arch = "wasm32"))]
    return native::cached();
    #[cfg(target_arch = "wasm32")]
    None
}

/// Called before drawing. Reinstall the host's font pack once the font is available.
pub fn poll(_ctx: &egui::Context) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    return native::poll(_ctx);
    #[cfg(target_arch = "wasm32")]
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_scripts_without_studio_or_system_fonts() {
        let mut defs = egui::FontDefinitions::empty();
        let family = egui::FontFamily::Proportional;
        for &(name, bytes) in BUNDLED {
            defs.font_data.insert(
                name.into(),
                std::sync::Arc::new(crate::gui::fallback_font_data(bytes)),
            );
            defs.families
                .entry(family.clone())
                .or_default()
                .push(name.into());
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let id = egui::FontId::proportional(24.0);
            for cp in [
                0x645, 0x9ac, 0x928, 0x10e5, 0x1781, 0x1019, 0xdc3, 0xe2a, 0x5e9, 0x41f, 0x3b1,
                0x1f600,
            ] {
                let c = char::from_u32(cp).unwrap();
                assert!(
                    ui.ctx().fonts_mut(|fonts| fonts.has_glyph(&id, c)),
                    "missing U+{cp:04X}"
                );
            }
            // Check color rendering as well as glyph coverage.
            let emoji = ui.ctx().fonts_mut(|fonts| {
                fonts.layout_no_wrap("\u{1f600}".into(), id, egui::Color32::WHITE)
            });
            assert!(!emoji.rows[0]
                .row
                .visuals
                .color_glyph_vertex_starts
                .is_empty());
        });
        output.textures_delta.clear();
    }
}
