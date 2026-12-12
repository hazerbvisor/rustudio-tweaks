//! Studio-local opt-ins. The running process keeps startup values for
//! restart-only features, even if the dialog is opened and saved twice.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    sync::{LazyLock, RwLock},
};

pub struct Feature {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub docs_url: &'static str,
    pub default_enabled: bool,
    pub requires_restart: bool,
    /// Serialized classes that cannot ship to live servers during this beta.
    pub publish_restricted_classes: &'static [&'static str],
}

pub const UI_BLUR: Feature = Feature {
    id: "ui_blur",
    title: "UIBlur",
    description: "Blur the 3D scene and interface behind a ScreenGui object. Add UIBlur to a frame, then adjust its strength, tint and transparency.",
    docs_url: "https://create.roblox.com/docs/reference/engine/classes/UIBlur",
    default_enabled: false,
    publish_restricted_classes: &["UIBlur"],
    requires_restart: !cfg!(target_arch = "wasm32"),
};
pub static REGISTRY: &[Feature] = &[UI_BLUR];

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct BetaFeatures {
    pub auto_enroll: bool,
    // Explicit choices take precedence over automatic enrollment.
    pub features: BTreeMap<String, bool>,
}

impl BetaFeatures {
    pub fn enabled(&self, feature: &Feature) -> bool {
        self.features
            .get(feature.id)
            .copied()
            .unwrap_or(self.auto_enroll || feature.default_enabled)
    }

    fn apply_live(&mut self, saved: &Self) {
        for feature in REGISTRY {
            if !feature.requires_restart {
                self.features
                    .insert(feature.id.into(), saved.enabled(feature));
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn path() -> io::Result<std::path::PathBuf> {
        Ok(dirs::config_dir()
            .ok_or_else(|| io::Error::other("No configuration directory"))?
            .join("rustudio/beta_features.json"))
    }

    fn load() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(data) = Self::path().ok().and_then(|path| std::fs::read(path).ok()) {
            return serde_json::from_slice(&data).unwrap_or_default();
        }
        Self::default()
    }

    pub fn saved() -> Self {
        STATE.read().unwrap().saved.clone()
    }

    pub fn save(&self) -> io::Result<()> {
        let mut state = STATE.write().unwrap();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = Self::path()?;
            std::fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
            std::fs::rename(tmp, path)?;
        }
        state.active.apply_live(self);
        state.saved = self.clone();
        Ok(())
    }
}

struct State {
    saved: BetaFeatures,
    active: BetaFeatures,
}
static STATE: LazyLock<RwLock<State>> = LazyLock::new(|| {
    let saved = BetaFeatures::load();
    RwLock::new(State {
        active: saved.clone(),
        saved,
    })
});

pub fn enabled(feature: &Feature) -> bool {
    STATE.read().unwrap().active.enabled(feature)
}

/// Inspect the same roots as place serialization. A collaborator can open a
/// place without opting in, and disabling an effect still serializes it.
pub fn check_publish(doc: &crate::doc::Document) -> Result<(), String> {
    let mut count = 0;
    let mut examples = Vec::new();
    for root in doc.save_roots() {
        for instance in doc.dom.descendants_of(root) {
            let class = instance.class.as_str();
            if !REGISTRY.iter().any(|feature| feature.publish_restricted_classes.contains(&class)) {
                continue;
            }
            count += 1;
            if examples.len() < 5 {
                let path = doc.dom.full_path_of(instance.referent(), ".");
                let mut short: String = path.chars().filter(|c| !c.is_control()).take(100).collect();
                if short.len() < path.len() {
                    short.push('…');
                }
                examples.push(format!("{class} — {short}"));
            }
        }
    }
    if count == 0 {
        return Ok(());
    }
    if count > examples.len() {
        examples.push(format!("… and {} more", count - examples.len()));
    }
    Err(format!(
        "This place contains Studio-only beta instances. Remove them before publishing to Roblox.\n\n{}",
        examples.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn beta_publish_skips_editor_services_and_matches_classes_only() {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = crate::doc::Document::new_place();
        let root = doc.dom.root_ref();
        let core = doc.dom.insert(root, InstanceBuilder::new("CoreGui"));
        doc.dom.insert(core, InstanceBuilder::new("UIBlur"));
        let folder = doc.dom.insert(root, InstanceBuilder::new("Folder").with_name("UIBlur"));
        assert!(check_publish(&doc).is_ok());
        for _ in 0..7 {
            doc.dom.insert(folder, InstanceBuilder::new("UIBlur"));
        }
        let error = check_publish(&doc).unwrap_err();
        assert!(error.contains("and 2 more"));
        assert_eq!(error.matches("UIBlur.UIBlur").count(), 5);
    }

    #[test]
    fn enrollment_and_explicit_opt_out_round_trip() {
        let mut flags = BetaFeatures::default();
        assert!(!flags.enabled(&UI_BLUR));
        flags.auto_enroll = true;
        assert!(flags.enabled(&UI_BLUR));
        flags.features.insert(UI_BLUR.id.into(), false);
        assert!(!flags.enabled(&UI_BLUR));
        assert_eq!(
            flags,
            serde_json::from_str(&serde_json::to_string(&flags).unwrap()).unwrap()
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn restart_only_changes_wait_for_reload() {
        let mut active = BetaFeatures::default();
        let saved = BetaFeatures {
            auto_enroll: true,
            ..Default::default()
        };
        active.apply_live(&saved);
        assert_ne!(active.enabled(&UI_BLUR), saved.enabled(&UI_BLUR));
    }
}
