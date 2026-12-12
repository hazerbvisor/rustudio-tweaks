//! A selection snapshot plus original media. The model retains its Roblox URIs.
use rbx_dom_weak::types::Ref;
use rustudio_core::{asset_import, doc::Document};
use std::collections::HashMap;

pub(crate) struct Bundle {
    pub bytes: Vec<u8>,
    pub saved: usize,
    pub missing: usize,
}

impl Bundle {
    pub fn summary(&self, name: &str) -> String {
        let mut message = format!("Exported model and {} asset files to {name}", self.saved);
        if self.missing > 0 {
            message.push_str(&format!(
                ". {} unavailable. See manifest.json for details.",
                self.missing
            ));
        }
        message
    }
}

pub(crate) fn build(doc: &Document, selection: &[Ref]) -> Result<Bundle, String> {
    #[cfg(not(target_arch = "wasm32"))]
    use crate::export_progress as progress;
    let roots = doc.top_level(selection);
    if roots.is_empty() {
        return Err("Select objects to export".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    progress::phase("Packaging model", "Collecting referenced assets");
    let mut files = vec![("model.rbxm".to_owned(), doc.encode(&roots, false)?)];
    let dir = doc.path.as_deref().and_then(std::path::Path::parent);
    let mut pending = roots.into_iter().rev().collect::<Vec<_>>();
    let mut sources = Vec::new();
    while let Some(r) = pending.pop() {
        #[cfg(not(target_arch = "wasm32"))]
        progress::check()?;
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        pending.extend(inst.children().iter().rev().copied());
        for asset in asset_import::exportable_assets_of(doc, r) {
            sources.push((r, asset));
        }
    }

    // A decal wrapper and its raw Roblox model can share a URI.
    let mut resolved = HashMap::new();
    let mut manifest = Vec::new();
    for (index, (r, asset)) in sources.iter().enumerate() {
        #[cfg(not(target_arch = "wasm32"))]
        {
            progress::check()?;
            progress::item("Collecting assets", &asset.stem, index, sources.len());
        }
        let key = (&asset.uri, asset.unwrap_decal);
        let result = resolved.entry(key).or_insert_with(|| {
            let bytes = asset_import::resolve_bundle_asset(asset, dir)?;
            let ext = asset_import::detect_asset_extension(&bytes).unwrap_or(asset.default_ext);
            let folder = match asset.default_ext {
                "mesh" => "meshes",
                "ogg" => "audio",
                "rbxm" => "animations",
                "mp4" => "video",
                _ => "images",
            };
            let name = format!("{folder}/{:04}_{}.{ext}", files.len(), asset.stem);
            files.push((name.clone(), bytes));
            Ok::<_, String>(name)
        });
        let mut path = Vec::new();
        let mut current = *r;
        while let Some(instance) = doc.dom.get_by_ref(current) {
            path.push(&instance.name);
            current = instance.parent();
        }
        path.reverse();
        manifest.push(serde_json::json!({
            "instance": path, "property": asset.property, "uri": asset.uri,
            "file": result.as_ref().ok(), "error": result.as_ref().err(),
        }));
    }
    let saved = files.len() - 1;
    let missing = resolved.len() - saved;
    files.push((
        "manifest.json".into(),
        serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?,
    ));
    let entries = files
        .iter()
        .map(|(name, bytes)| (name.clone(), bytes.as_slice()))
        .collect::<Vec<_>>();
    #[cfg(not(target_arch = "wasm32"))]
    progress::phase("Building ZIP", "Packing model and media");
    let bytes = crate::mesh_export::write_stored_zip(&entries)?;
    Ok(Bundle {
        bytes,
        saved,
        missing,
    })
}
