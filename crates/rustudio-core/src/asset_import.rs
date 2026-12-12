//! Local asset importer for models, 3D meshes, images, animations, and sounds.
//!
//! Converts dropped or file-picked assets (`.rbxm`, `.rbxmx`, `.fbx`, `.obj`,
//! `.gltf`, `.glb`, `.mesh`, `.png`, `.jpg`, `.jpeg`, `.bmp`, `.tga`, `.dds`,
//! `.mp3`, `.ogg`, `.wav`, `.flac`) into a `WeakDom` ready to paste into a
//! place, registering generated mesh/texture/audio payloads under
//! `rbxtemp://rustudio/import/...` so they work identically across desktop
//! (Windows, Linux, macOS), native iOS, and Web (`wasm32`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use glam::{Mat3, Mat4, Quat, Vec2, Vec3};
use rbx_dom_weak::types::{CFrame, Color3, Content, ContentId, Enum, Matrix3, Ref, UDim, UDim2, Variant, Vector3};
use rbx_dom_weak::{InstanceBuilder, WeakDom};

use crate::{assets, doc, fbx, fbx_anim, mesh, texture};

/// All file extensions supported by the local asset importer.
pub const ALL_IMPORT_EXTENSIONS: &[&str] = &[
    "rbxm", "rbxmx", "fbx", "obj", "gltf", "glb", "mesh", "png", "jpg", "jpeg", "bmp", "tga",
    "dds", "mp3", "ogg", "wav", "flac",
];

/// 3D model and mesh file extensions for the Import 3D dialog.
pub const MESH_3D_EXTENSIONS: &[&str] = &["fbx", "obj", "gltf", "glb", "mesh"];

/// Image file extensions for local image/decal import.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "bmp", "tga", "dds"];

/// Audio file extensions for local sound import.
pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "ogg", "wav", "flac"];

/// Where an imported asset will be parented (controls how images are wrapped).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Workspace,
    BasePart,
    GuiObject,
}

static IMPORT_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_import_id() -> u64 {
    IMPORT_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// True if `ext` (case-insensitive, without leading dot) is supported for local import.
pub fn is_supported_import_ext(ext: &str) -> bool {
    let lower = ext.to_ascii_lowercase();
    ALL_IMPORT_EXTENSIONS.contains(&lower.as_str())
}

fn file_stem(filename: &str) -> String {
    Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ImportedAsset")
        .to_string()
}

fn file_ext(filename: &str) -> String {
    Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn register_uri(batch: u64, slot: &str, bytes: Vec<u8>) -> String {
    let uri = format!("rbxtemp://rustudio/import/{batch}/{slot}");
    assets::register_generated(&uri, bytes);
    uri
}

/// Imports raw file bytes into a `WeakDom` ready for pasting into a document.
/// `base_dir` (optional, native only) enables loading external sibling `.bin`,
/// `.mtl`, and texture files referenced by `.gltf` / `.obj` / `.fbx`.
pub fn import_local_bytes(
    filename: &str,
    bytes: &[u8],
    base_dir: Option<&Path>,
    target: TargetKind,
) -> Result<WeakDom, String> {
    if bytes.is_empty() {
        return Err(format!("{filename}: file is empty"));
    }
    let ext = file_ext(filename);
    let stem = file_stem(filename);
    match ext.as_str() {
        "rbxm" | "rbxmx" => doc::Document::decode(bytes),
        "fbx" => import_fbx_dom(&stem, bytes, base_dir),
        "glb" | "gltf" => import_gltf_dom(&stem, bytes, base_dir),
        "obj" => import_obj_dom(&stem, bytes, base_dir),
        "mesh" => import_roblox_mesh_dom(&stem, bytes),
        "png" | "jpg" | "jpeg" | "bmp" | "tga" | "dds" => {
            import_image_dom(&stem, &ext, bytes, target)
        }
        "mp3" | "ogg" | "wav" | "flac" => import_audio_dom(&stem, &ext, bytes),
        _ => {
            // Fall back to magic-byte detection when the filename lacks an extension.
            if bytes.starts_with(b"<roblox") || bytes.starts_with(b"<?xml") {
                doc::Document::decode(bytes)
            } else if fbx::is_fbx(bytes) {
                import_fbx_dom(&stem, bytes, base_dir)
            } else if bytes.starts_with(b"glTF") {
                import_gltf_dom(&stem, bytes, base_dir)
            } else if bytes.starts_with(b"version ") {
                import_roblox_mesh_dom(&stem, bytes)
            } else if texture::is_supported_image(bytes) {
                import_image_dom(&stem, "png", bytes, target)
            } else if is_audio_magic(bytes) {
                import_audio_dom(&stem, "bin", bytes)
            } else {
                Err(format!("{filename}: unsupported asset format"))
            }
        }
    }
}

/// Convenience wrapper for native paths.
pub fn import_local_file(path: &Path, target: TargetKind) -> Result<WeakDom, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    import_local_bytes(name, &bytes, path.parent(), target)
}

// ---------------------------------------------------------------------------
// FBX (meshes + embedded/sibling textures, or animation-only KeyframeSequence)
// ---------------------------------------------------------------------------

fn import_fbx_dom(stem: &str, bytes: &[u8], base_dir: Option<&Path>) -> Result<WeakDom, String> {
    let nodes = match fbx::import(bytes) {
        Ok(n) if n.iter().any(|x| x.mesh.is_some()) => n,
        mesh_res => {
            // Animation-only FBX: import as a KeyframeSequence so it can be
            // loaded into the Animation Editor or played on a rig.
            if let Ok(clip) = fbx_anim::read(bytes, true) {
                if !clip.bones.is_empty() && !clip.times.is_empty() {
                    return build_keyframe_sequence_dom(stem, &clip);
                }
            }
            return Err(match mesh_res {
                Ok(_) => "FBX file contains no meshes or animations".into(),
                Err(e) => e,
            });
        }
    };

    let batch = next_import_id();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let model = dom.insert(root, InstanceBuilder::new("Model").with_name(stem.to_string()));
    let mut made: Vec<Ref> = Vec::with_capacity(nodes.len());

    for (i, n) in nodes.iter().enumerate() {
        let parent = n.parent.and_then(|p| made.get(p).copied()).unwrap_or(model);
        let r = match &n.mesh {
            Some(g) => {
                let mesh_uri = register_uri(batch, &format!("fbx_{i}.mesh"), fbx::mesh_v2(g));
                let tex_uri = n.texture.as_ref().and_then(|(tex_name, data)| {
                    if !data.is_empty() {
                        Some(register_uri(batch, &format!("fbx_{i}.tex"), data.clone()))
                    } else {
                        read_sibling_file(base_dir, tex_name)
                            .map(|b| register_uri(batch, &format!("fbx_{i}.tex"), b))
                    }
                });
                let (centre, size) = bounds_of(&g.positions);
                let color = n.color.unwrap_or([163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0]);
                let name = if n.name.is_empty() {
                    format!("{stem}_{i}")
                } else {
                    n.name.clone()
                };
                let b = mesh_part_builder(&name, &mesh_uri, tex_uri.as_deref(), centre, size, color, 0.0);
                dom.insert(parent, b)
            }
            None => dom.insert(
                parent,
                InstanceBuilder::new("Model").with_name(if n.name.is_empty() {
                    format!("Group_{i}")
                } else {
                    n.name.clone()
                }),
            ),
        };
        made.push(r);
    }
    // If the FBX also carries animation tracks, attach a KeyframeSequence under
    // AnimSaves so the Animation Editor can load it straight away.
    if let Ok(clip) = fbx_anim::read(bytes, true) {
        if !clip.bones.is_empty() && !clip.times.is_empty() {
            let saves = dom.insert(model, InstanceBuilder::new("Model").with_name("AnimSaves"));
            insert_fbx_keyframe_sequence(&mut dom, saves, stem, &clip);
        }
    }
    Ok(dom)
}

fn build_keyframe_sequence_dom(stem: &str, clip: &fbx_anim::Clip) -> Result<WeakDom, String> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    insert_fbx_keyframe_sequence(&mut dom, root, stem, clip);
    Ok(dom)
}

fn insert_fbx_keyframe_sequence(dom: &mut WeakDom, parent: Ref, stem: &str, clip: &fbx_anim::Clip) {
    let ks_name = if clip.name.is_empty() {
        stem.to_string()
    } else {
        clip.name.clone()
    };
    let ks = dom.insert(
        parent,
        InstanceBuilder::new("KeyframeSequence")
            .with_name(ks_name)
            .with_property("Loop", Variant::Bool(true))
            .with_property("Priority", Variant::Enum(Enum::from_u32(1000))),
    );
    for (frame_idx, &t) in clip.times.iter().enumerate() {
        let kf = dom.insert(
            ks,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(t.max(0.0) as f32)),
        );
        let mut made: Vec<Ref> = Vec::with_capacity(clip.bones.len());
        for bone in &clip.bones {
            let parent = bone.parent.and_then(|p| made.get(p).copied()).unwrap_or(kf);
            let xf = bone.poses.get(frame_idx).copied().unwrap_or(fbx_anim::Xf::IDENTITY);
            let cf = CFrame::new(
                Vector3::new(xf.pos.x as f32, xf.pos.y as f32, xf.pos.z as f32),
                Matrix3::new(
                    Vector3::new(xf.rot.x_axis.x as f32, xf.rot.y_axis.x as f32, xf.rot.z_axis.x as f32),
                    Vector3::new(xf.rot.x_axis.y as f32, xf.rot.y_axis.y as f32, xf.rot.z_axis.y as f32),
                    Vector3::new(xf.rot.x_axis.z as f32, xf.rot.y_axis.z as f32, xf.rot.z_axis.z as f32),
                ),
            );
            let r = dom.insert(
                parent,
                InstanceBuilder::new("Pose")
                    .with_name(bone.name.clone())
                    .with_property("CFrame", Variant::CFrame(cf))
                    .with_property("Weight", Variant::Float32(1.0)),
            );
            made.push(r);
        }
    }
}

// ---------------------------------------------------------------------------
// Wavefront OBJ (+ optional sibling .mtl diffuse color/texture) & Roblox .mesh
// ---------------------------------------------------------------------------

fn import_obj_dom(stem: &str, bytes: &[u8], base_dir: Option<&Path>) -> Result<WeakDom, String> {
    let parsed = mesh::parse(bytes)?;
    let batch = next_import_id();
    let mesh_uri = register_uri(batch, "model.obj", bytes.to_vec());
    let (mut color, mut tex_uri) = ([163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0], None);
    if let Some(dir) = base_dir {
        if let Some((kd, map_kd)) = parse_obj_mtl(bytes, dir) {
            if let Some(c) = kd {
                color = c;
            }
            if let Some(tex_bytes) = map_kd {
                tex_uri = Some(register_uri(batch, "albedo.tex", tex_bytes));
            }
        }
    }
    let size = (parsed.max - parsed.min).max(Vec3::splat(0.001));
    let centre = (parsed.min + parsed.max) * 0.5;
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        mesh_part_builder(stem, &mesh_uri, tex_uri.as_deref(), centre, size, color, 0.0),
    );
    Ok(dom)
}

fn parse_obj_mtl(obj_bytes: &[u8], base_dir: &Path) -> Option<(Option<[f32; 3]>, Option<Vec<u8>>)> {
    let text = std::str::from_utf8(obj_bytes).ok()?;
    let mtl_rel = text.lines().find_map(|line| {
        let l = line.trim();
        l.strip_prefix("mtllib ").map(str::trim)
    })?;
    let mtl_bytes = read_sibling_file(Some(base_dir), mtl_rel)?;
    let mtl_text = std::str::from_utf8(&mtl_bytes).ok()?;
    let mut kd = None;
    let mut map_kd = None;
    for line in mtl_text.lines() {
        let l = line.trim();
        if kd.is_none() {
            if let Some(rest) = l.strip_prefix("Kd ") {
                let nums: Vec<f32> = rest
                    .split_whitespace()
                    .filter_map(|t| t.parse::<f32>().ok())
                    .collect();
                if nums.len() >= 3 {
                    kd = Some([
                        nums[0].clamp(0.0, 1.0),
                        nums[1].clamp(0.0, 1.0),
                        nums[2].clamp(0.0, 1.0),
                    ]);
                }
            }
        }
        if map_kd.is_none() {
            if let Some(rest) = l.strip_prefix("map_Kd ") {
                // Skip optional MTL texture flags (-s, -o, etc.) and take the path.
                let tex_rel = rest.split_whitespace().last().unwrap_or("").trim();
                if let Some(b) = read_sibling_file(Some(base_dir), tex_rel) {
                    if texture::is_supported_image(&b) {
                        map_kd = Some(b);
                    }
                }
            }
        }
    }
    Some((kd, map_kd))
}

fn import_roblox_mesh_dom(stem: &str, bytes: &[u8]) -> Result<WeakDom, String> {
    let parsed = mesh::parse(bytes)?;
    let batch = next_import_id();
    let mesh_uri = register_uri(batch, "model.mesh", bytes.to_vec());
    let size = (parsed.max - parsed.min).max(Vec3::splat(0.001));
    let centre = (parsed.min + parsed.max) * 0.5;
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        mesh_part_builder(
            stem,
            &mesh_uri,
            None,
            centre,
            size,
            [163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0],
            0.0,
        ),
    );
    Ok(dom)
}

// ---------------------------------------------------------------------------
// glTF 2.0 / GLB (zero-dependency JSON + BIN importer with PBR SurfaceAppearance)
// ---------------------------------------------------------------------------

/// Roblox standard conversion: 1 stud = 0.28 m (matches `GltfExporter`).
const GLTF_STUDS_PER_METER: f32 = 1.0 / 0.28;

fn import_gltf_dom(stem: &str, bytes: &[u8], base_dir: Option<&Path>) -> Result<WeakDom, String> {
    let (json, bin_chunk): (serde_json::Value, Option<&[u8]>) = if bytes.starts_with(b"glTF") {
        parse_glb(bytes)?
    } else {
        let v = serde_json::from_slice(bytes).map_err(|e| format!("glTF JSON error: {e}"))?;
        (v, None)
    };

    // Load all buffers (BIN chunk, data URI, or sibling file).
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    if let Some(arr) = json.get("buffers").and_then(|v| v.as_array()) {
        for (idx, buf) in arr.iter().enumerate() {
            if let Some(uri) = buf.get("uri").and_then(|u| u.as_str()) {
                if let Some(decoded) = decode_data_uri(uri) {
                    buffers.push(decoded);
                } else if let Some(file_bytes) = read_sibling_file(base_dir, uri) {
                    buffers.push(file_bytes);
                } else {
                    return Err(format!("glTF buffer {idx} ({uri}) could not be loaded"));
                }
            } else if idx == 0 {
                if let Some(bin) = bin_chunk {
                    buffers.push(bin.to_vec());
                } else {
                    return Err("GLB missing BIN chunk for buffer 0".into());
                }
            } else {
                return Err(format!("glTF buffer {idx} has no uri"));
            }
        }
    }

    let buffer_views = json
        .get("bufferViews")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let accessors = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Load all images (from bufferView, data URI, or sibling file).
    let mut image_bytes: Vec<Option<Vec<u8>>> = Vec::new();
    if let Some(imgs) = json.get("images").and_then(|v| v.as_array()) {
        for img in imgs {
            let data = if let Some(bv_idx) = img.get("bufferView").and_then(|v| v.as_u64()) {
                gltf_buffer_view_slice(&buffers, &buffer_views, bv_idx as usize).map(|s| s.to_vec())
            } else if let Some(uri) = img.get("uri").and_then(|u| u.as_str()) {
                decode_data_uri(uri).or_else(|| read_sibling_file(base_dir, uri))
            } else {
                None
            };
            image_bytes.push(data.filter(|b| texture::is_supported_image(b)));
        }
    }

    let textures = json
        .get("textures")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let materials = json
        .get("materials")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let meshes = json
        .get("meshes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let nodes = json
        .get("nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let batch = next_import_id();
    let mut reg_images: HashMap<usize, String> = HashMap::new();
    let mut reg_rough: HashMap<usize, String> = HashMap::new();
    let mut reg_metal: HashMap<usize, String> = HashMap::new();

    let mut image_uri = |tex_idx: usize| -> Option<String> {
        let img_idx = textures.get(tex_idx)?.get("source")?.as_u64()? as usize;
        if let Some(u) = reg_images.get(&img_idx) {
            return Some(u.clone());
        }
        let raw = image_bytes.get(img_idx)?.as_ref()?;
        let u = register_uri(batch, &format!("gltf_img_{img_idx}.tex"), raw.clone());
        reg_images.insert(img_idx, u.clone());
        Some(u)
    };

    let mut split_mr = |tex_idx: usize| -> (Option<String>, Option<String>) {
        let Some(img_idx) = textures
            .get(tex_idx)
            .and_then(|t| t.get("source"))
            .and_then(|s| s.as_u64())
            .map(|s| s as usize)
        else {
            return (None, None);
        };
        if let (Some(r), Some(m)) = (reg_rough.get(&img_idx), reg_metal.get(&img_idx)) {
            return (Some(r.clone()), Some(m.clone()));
        }
        let Some(raw) = image_bytes.get(img_idx).and_then(|o| o.as_ref()) else {
            return (None, None);
        };
        let Ok(rgba) = texture::decode(raw) else {
            return (None, None);
        };
        // glTF metallicRoughnessTexture packs roughness in G and metalness in B.
        let rough_png = encode_channel_png(&rgba, 1);
        let metal_png = encode_channel_png(&rgba, 2);
        let r_uri = rough_png.map(|b| {
            let u = register_uri(batch, &format!("gltf_rough_{img_idx}.png"), b);
            reg_rough.insert(img_idx, u.clone());
            u
        });
        let m_uri = metal_png.map(|b| {
            let u = register_uri(batch, &format!("gltf_metal_{img_idx}.png"), b);
            reg_metal.insert(img_idx, u.clone());
            u
        });
        (r_uri, m_uri)
    };

    // Determine root nodes from the default scene (or all unreferenced nodes).
    let scene_roots: Vec<usize> = if let Some(scenes) = json.get("scenes").and_then(|v| v.as_array()) {
        let idx = json.get("scene").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        scenes
            .get(idx)
            .and_then(|s| s.get("nodes"))
            .and_then(|n| n.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_u64().map(|x| x as usize)).collect())
            .unwrap_or_default()
    } else {
        (0..nodes.len()).collect()
    };

    struct PrimOut {
        name: String,
        geom: fbx::Geometry,
        color: [f32; 3],
        alpha: f32,
        alpha_mode: u32,
        base_tex: Option<String>,
        normal_tex: Option<String>,
        rough_tex: Option<String>,
        metal_tex: Option<String>,
        emissive_tex: Option<String>,
        emissive_factor: [f32; 3],
    }

    let mut out_prims: Vec<PrimOut> = Vec::new();
    let mut stack: Vec<(usize, Mat4)> = scene_roots
        .into_iter()
        .rev()
        .map(|i| (i, Mat4::from_scale(Vec3::splat(GLTF_STUDS_PER_METER))))
        .collect();

    while let Some((node_idx, parent_xform)) = stack.pop() {
        let Some(node) = nodes.get(node_idx) else {
            continue;
        };
        let local = gltf_node_matrix(node);
        let world = parent_xform * local;
        let normal_mat = Mat3::from_mat4(world).inverse().transpose();
        let node_name = node
            .get("name")
            .and_then(|n| n.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(mesh_idx) = node.get("mesh").and_then(|v| v.as_u64()).map(|v| v as usize) {
            if let Some(m) = meshes.get(mesh_idx) {
                let mesh_name = m
                    .get("name")
                    .and_then(|n| n.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| node_name.clone())
                    .unwrap_or_else(|| format!("{stem}_{mesh_idx}"));
                if let Some(prims) = m.get("primitives").and_then(|p| p.as_array()) {
                    for (pi, prim) in prims.iter().enumerate() {
                        let mode = prim.get("mode").and_then(|v| v.as_u64()).unwrap_or(4);
                        if mode != 4 {
                            continue; // only triangles
                        }
                        let Some(attrs) = prim.get("attributes").and_then(|a| a.as_object()) else {
                            continue;
                        };
                        let Some(pos_acc) = attrs.get("POSITION").and_then(|v| v.as_u64()) else {
                            continue;
                        };
                        let Some(raw_pos) = gltf_read_vec3(&buffers, &buffer_views, &accessors, pos_acc as usize) else {
                            continue;
                        };
                        let raw_nrm = attrs
                            .get("NORMAL")
                            .and_then(|v| v.as_u64())
                            .and_then(|i| gltf_read_vec3(&buffers, &buffer_views, &accessors, i as usize));
                        let raw_uv = attrs
                            .get("TEXCOORD_0")
                            .and_then(|v| v.as_u64())
                            .and_then(|i| gltf_read_vec2(&buffers, &buffer_views, &accessors, i as usize));
                        let indices: Vec<usize> = match prim.get("indices").and_then(|v| v.as_u64()) {
                            Some(i) => gltf_read_indices(&buffers, &buffer_views, &accessors, i as usize)
                                .unwrap_or_default(),
                            None => (0..raw_pos.len()).collect(),
                        };
                        if indices.len() < 3 {
                            continue;
                        }
                        let flip_winding = world.determinant() < 0.0;
                        let mut positions = Vec::with_capacity(indices.len());
                        let mut normals = Vec::with_capacity(indices.len());
                        let mut uvs = Vec::with_capacity(indices.len());
                        for tri in indices.chunks_exact(3) {
                            let tri = if flip_winding {
                                [tri[0], tri[2], tri[1]]
                            } else {
                                [tri[0], tri[1], tri[2]]
                            };
                            let (Some(&a), Some(&b), Some(&c)) =
                                (raw_pos.get(tri[0]), raw_pos.get(tri[1]), raw_pos.get(tri[2]))
                            else {
                                continue;
                            };
                            let pa = world.transform_point3(a);
                            let pb = world.transform_point3(b);
                            let pc = world.transform_point3(c);
                            let flat = (pb - pa).cross(pc - pa).normalize_or_zero();
                            for (idx, p) in [(tri[0], pa), (tri[1], pb), (tri[2], pc)] {
                                positions.push(p);
                                let n = raw_nrm
                                    .as_ref()
                                    .and_then(|ns| ns.get(idx).copied())
                                    .map(|v| (normal_mat * v).normalize_or_zero())
                                    .filter(|v| v.length_squared() > 1e-6)
                                    .unwrap_or(flat);
                                normals.push(n);
                                uvs.push(
                                    raw_uv
                                        .as_ref()
                                        .and_then(|us| us.get(idx).copied())
                                        .unwrap_or(Vec2::ZERO),
                                );
                            }
                        }
                        if positions.is_empty() {
                            continue;
                        }
                        let mut color = [1.0f32; 3];
                        let mut alpha = 1.0f32;
                        let mut alpha_mode = 0u32;
                        let mut base_tex = None;
                        let mut normal_tex = None;
                        let mut rough_tex = None;
                        let mut metal_tex = None;
                        let mut emissive_tex = None;
                        let mut emissive_factor = [0.0f32; 3];
                        if let Some(mat_idx) = prim.get("material").and_then(|v| v.as_u64()) {
                            if let Some(mat) = materials.get(mat_idx as usize) {
                                if let Some(pbr) = mat.get("pbrMetallicRoughness") {
                                    if let Some(f) = pbr.get("baseColorFactor").and_then(|v| v.as_array()) {
                                        if f.len() >= 4 {
                                            color = [
                                                linear_to_srgb(f[0].as_f64().unwrap_or(1.0) as f32),
                                                linear_to_srgb(f[1].as_f64().unwrap_or(1.0) as f32),
                                                linear_to_srgb(f[2].as_f64().unwrap_or(1.0) as f32),
                                            ];
                                            alpha = (f[3].as_f64().unwrap_or(1.0) as f32).clamp(0.0, 1.0);
                                        }
                                    }
                                    if let Some(ti) = pbr
                                        .get("baseColorTexture")
                                        .and_then(|t| t.get("index"))
                                        .and_then(|i| i.as_u64())
                                    {
                                        base_tex = image_uri(ti as usize);
                                    }
                                    if let Some(ti) = pbr
                                        .get("metallicRoughnessTexture")
                                        .and_then(|t| t.get("index"))
                                        .and_then(|i| i.as_u64())
                                    {
                                        let (r_u, m_u) = split_mr(ti as usize);
                                        rough_tex = r_u;
                                        metal_tex = m_u;
                                    }
                                }
                                if let Some(ti) = mat
                                    .get("normalTexture")
                                    .and_then(|t| t.get("index"))
                                    .and_then(|i| i.as_u64())
                                {
                                    normal_tex = image_uri(ti as usize);
                                }
                                if let Some(ti) = mat
                                    .get("emissiveTexture")
                                    .and_then(|t| t.get("index"))
                                    .and_then(|i| i.as_u64())
                                {
                                    emissive_tex = image_uri(ti as usize);
                                }
                                if let Some(ef) = mat.get("emissiveFactor").and_then(|v| v.as_array()) {
                                    if ef.len() >= 3 {
                                        emissive_factor = [
                                            ef[0].as_f64().unwrap_or(0.0) as f32,
                                            ef[1].as_f64().unwrap_or(0.0) as f32,
                                            ef[2].as_f64().unwrap_or(0.0) as f32,
                                        ];
                                    }
                                }
                                alpha_mode = match mat.get("alphaMode").and_then(|v| v.as_str()) {
                                    Some("BLEND") | Some("MASK") => 1,
                                    _ => 0,
                                };
                            }
                        }
                        let prim_name = if prims.len() == 1 {
                            mesh_name.clone()
                        } else {
                            format!("{mesh_name}_{pi}")
                        };
                        out_prims.push(PrimOut {
                            name: prim_name,
                            geom: fbx::Geometry { positions, normals, uvs },
                            color,
                            alpha,
                            alpha_mode,
                            base_tex,
                            normal_tex,
                            rough_tex,
                            metal_tex,
                            emissive_tex,
                            emissive_factor,
                        });
                    }
                }
            }
        }

        if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
            for c in children.iter().rev() {
                if let Some(ci) = c.as_u64() {
                    stack.push((ci as usize, world));
                }
            }
        }
    }

    let animations = gltf_parse_animations(&json, &nodes, &buffers, &buffer_views, &accessors, stem);

    if out_prims.is_empty() && animations.is_empty() {
        return Err("glTF file contains no triangle meshes or animations".into());
    }

    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    if out_prims.is_empty() {
        for clip in &animations {
            insert_fbx_keyframe_sequence(&mut dom, root, stem, clip);
        }
        return Ok(dom);
    }

    let container = if out_prims.len() > 1 || !animations.is_empty() {
        dom.insert(root, InstanceBuilder::new("Model").with_name(stem.to_string()))
    } else {
        root
    };

    for (i, p) in out_prims.into_iter().enumerate() {
        let mesh_uri = register_uri(batch, &format!("gltf_{i}.mesh"), fbx::mesh_v2(&p.geom));
        let (centre, size) = bounds_of(&p.geom.positions);
        let needs_sa = p.normal_tex.is_some()
            || p.rough_tex.is_some()
            || p.metal_tex.is_some()
            || p.emissive_tex.is_some()
            || (p.base_tex.is_some() && p.alpha_mode != 0);
        let direct_tex = (!needs_sa).then_some(p.base_tex.as_deref()).flatten();
        let part_ref = dom.insert(
            container,
            mesh_part_builder(&p.name, &mesh_uri, direct_tex, centre, size, p.color, 1.0 - p.alpha),
        );
        if needs_sa {
            let mut sa = InstanceBuilder::new("SurfaceAppearance")
                .with_name("SurfaceAppearance")
                .with_property("AlphaMode", Variant::Enum(Enum::from_u32(p.alpha_mode)))
                .with_property("Color", Variant::Color3(Color3::new(p.color[0], p.color[1], p.color[2])));
            if let Some(u) = &p.base_tex {
                sa = sa
                    .with_property("ColorMap", Variant::ContentId(ContentId::from(u.as_str())))
                    .with_property("ColorMapContent", Variant::Content(Content::from_uri(u.as_str())));
            }
            if let Some(u) = &p.normal_tex {
                sa = sa
                    .with_property("NormalMap", Variant::ContentId(ContentId::from(u.as_str())))
                    .with_property("NormalMapContent", Variant::Content(Content::from_uri(u.as_str())));
            }
            if let Some(u) = &p.rough_tex {
                sa = sa
                    .with_property("RoughnessMap", Variant::ContentId(ContentId::from(u.as_str())))
                    .with_property("RoughnessMapContent", Variant::Content(Content::from_uri(u.as_str())));
            }
            if let Some(u) = &p.metal_tex {
                sa = sa
                    .with_property("MetalnessMap", Variant::ContentId(ContentId::from(u.as_str())))
                    .with_property("MetalnessMapContent", Variant::Content(Content::from_uri(u.as_str())));
            }
            if let Some(u) = &p.emissive_tex {
                let tint = p.emissive_factor.map(linear_to_srgb);
                sa = sa
                    .with_property("EmissiveMaskContent", Variant::Content(Content::from_uri(u.as_str())))
                    .with_property("EmissiveStrength", Variant::Float32(1.0))
                    .with_property("EmissiveTint", Variant::Color3(Color3::new(tint[0], tint[1], tint[2])));
            }
            dom.insert(part_ref, sa);
        }
    }
    if !animations.is_empty() {
        let saves = dom.insert(container, InstanceBuilder::new("Model").with_name("AnimSaves"));
        for clip in &animations {
            insert_fbx_keyframe_sequence(&mut dom, saves, stem, clip);
        }
    }
    Ok(dom)
}

fn gltf_read_scalars(
    buffers: &[Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    idx: usize,
) -> Option<Vec<f32>> {
    let (data, count, stride, comp_type) = gltf_accessor_layout(buffers, views, accessors, idx, 4)?;
    if comp_type != 5126 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * stride;
        out.push(f32::from_le_bytes(data[o..o + 4].try_into().ok()?));
    }
    Some(out)
}

fn gltf_read_quat(
    buffers: &[Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    idx: usize,
) -> Option<Vec<Quat>> {
    let acc = accessors.get(idx)?;
    let comp_type = acc.get("componentType")?.as_u64()?;
    let elem = match comp_type {
        5126 => 16,
        5122 | 5123 => 8,
        5120 | 5121 => 4,
        _ => return None,
    };
    let (data, count, stride, _) = gltf_accessor_layout(buffers, views, accessors, idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * stride;
        let q = match comp_type {
            5126 => Quat::from_xyzw(
                f32::from_le_bytes(data[o..o + 4].try_into().ok()?),
                f32::from_le_bytes(data[o + 4..o + 8].try_into().ok()?),
                f32::from_le_bytes(data[o + 8..o + 12].try_into().ok()?),
                f32::from_le_bytes(data[o + 12..o + 16].try_into().ok()?),
            ),
            5122 => Quat::from_xyzw(
                (i16::from_le_bytes(data[o..o + 2].try_into().ok()?) as f32 / 32767.0).max(-1.0),
                (i16::from_le_bytes(data[o + 2..o + 4].try_into().ok()?) as f32 / 32767.0).max(-1.0),
                (i16::from_le_bytes(data[o + 4..o + 6].try_into().ok()?) as f32 / 32767.0).max(-1.0),
                (i16::from_le_bytes(data[o + 6..o + 8].try_into().ok()?) as f32 / 32767.0).max(-1.0),
            ),
            5123 => Quat::from_xyzw(
                u16::from_le_bytes(data[o..o + 2].try_into().ok()?) as f32 / 65535.0,
                u16::from_le_bytes(data[o + 2..o + 4].try_into().ok()?) as f32 / 65535.0,
                u16::from_le_bytes(data[o + 4..o + 6].try_into().ok()?) as f32 / 65535.0,
                u16::from_le_bytes(data[o + 6..o + 8].try_into().ok()?) as f32 / 65535.0,
            ),
            5120 => Quat::from_xyzw(
                (data[o] as i8 as f32 / 127.0).max(-1.0),
                (data[o + 1] as i8 as f32 / 127.0).max(-1.0),
                (data[o + 2] as i8 as f32 / 127.0).max(-1.0),
                (data[o + 3] as i8 as f32 / 127.0).max(-1.0),
            ),
            5121 => Quat::from_xyzw(
                data[o] as f32 / 255.0,
                data[o + 1] as f32 / 255.0,
                data[o + 2] as f32 / 255.0,
                data[o + 3] as f32 / 255.0,
            ),
            _ => return None,
        };
        out.push(if q.length_squared() > 1e-12 { q.normalize() } else { Quat::IDENTITY });
    }
    Some(out)
}

fn gltf_node_rest_tr(node: &serde_json::Value) -> (Vec3, Quat) {
    let m = gltf_node_matrix(node);
    let (_, r, t) = m.to_scale_rotation_translation();
    (t, if r.length_squared() > 1e-12 { r.normalize() } else { Quat::IDENTITY })
}

fn gltf_parse_animations(
    json: &serde_json::Value,
    nodes: &[serde_json::Value],
    buffers: &[Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    stem: &str,
) -> Vec<fbx_anim::Clip> {
    let Some(anims) = json.get("animations").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut node_parent: Vec<Option<usize>> = vec![None; nodes.len()];
    for (p, node) in nodes.iter().enumerate() {
        if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
            for c in children {
                if let Some(ci) = c.as_u64().map(|x| x as usize) {
                    if ci < node_parent.len() {
                        node_parent[ci] = Some(p);
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for (ai, anim) in anims.iter().enumerate() {
        let Some(samplers) = anim.get("samplers").and_then(|v| v.as_array()) else {
            continue;
        };
        let Some(channels) = anim.get("channels").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut t_tracks: HashMap<usize, Vec<(f32, Vec3)>> = HashMap::new();
        let mut r_tracks: HashMap<usize, Vec<(f32, Quat)>> = HashMap::new();
        let mut time_ms: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();

        for ch in channels {
            let Some(s_idx) = ch.get("sampler").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                continue;
            };
            let Some(target) = ch.get("target") else { continue };
            let Some(n_idx) = target.get("node").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                continue;
            };
            let Some(path) = target.get("path").and_then(|v| v.as_str()) else { continue };
            let Some(sampler) = samplers.get(s_idx) else { continue };
            let interp = sampler.get("interpolation").and_then(|v| v.as_str()).unwrap_or("LINEAR");
            let step = if interp == "CUBICSPLINE" { 3 } else { 1 };
            let val_offset = if interp == "CUBICSPLINE" { 1 } else { 0 };
            let Some(in_acc) = sampler.get("input").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                continue;
            };
            let Some(out_acc) = sampler.get("output").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                continue;
            };
            let Some(times) = gltf_read_scalars(buffers, views, accessors, in_acc) else {
                continue;
            };
            match path {
                "translation" => {
                    let Some(vals) = gltf_read_vec3(buffers, views, accessors, out_acc) else {
                        continue;
                    };
                    let mut pairs = Vec::with_capacity(times.len());
                    for (k, &t) in times.iter().enumerate() {
                        if let Some(&v) = vals.get(k * step + val_offset) {
                            let t = t.max(0.0);
                            time_ms.insert((t * 1000.0).round() as i64);
                            pairs.push((t, v));
                        }
                    }
                    if !pairs.is_empty() {
                        t_tracks.insert(n_idx, pairs);
                    }
                }
                "rotation" => {
                    let Some(vals) = gltf_read_quat(buffers, views, accessors, out_acc) else {
                        continue;
                    };
                    let mut pairs = Vec::with_capacity(times.len());
                    for (k, &t) in times.iter().enumerate() {
                        if let Some(&q) = vals.get(k * step + val_offset) {
                            let t = t.max(0.0);
                            time_ms.insert((t * 1000.0).round() as i64);
                            pairs.push((t, q));
                        }
                    }
                    if !pairs.is_empty() {
                        r_tracks.insert(n_idx, pairs);
                    }
                }
                _ => {}
            }
        }

        if time_ms.is_empty() || (t_tracks.is_empty() && r_tracks.is_empty()) {
            continue;
        }
        let times: Vec<f64> = time_ms.into_iter().map(|ms| ms as f64 / 1000.0).collect();

        // Collect all targeted nodes plus their ancestor chain so Pose hierarchy stays intact.
        let mut needed: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        for &n in t_tracks.keys().chain(r_tracks.keys()) {
            let mut cur = Some(n);
            while let Some(idx) = cur {
                if !needed.insert(idx) {
                    break;
                }
                cur = node_parent.get(idx).copied().flatten();
            }
        }
        // Topological order: parents before children.
        let mut ordered: Vec<usize> = Vec::with_capacity(needed.len());
        let mut placed: std::collections::HashSet<usize> = std::collections::HashSet::new();
        fn visit(
            n: usize,
            needed: &std::collections::BTreeSet<usize>,
            node_parent: &[Option<usize>],
            placed: &mut std::collections::HashSet<usize>,
            ordered: &mut Vec<usize>,
        ) {
            if placed.contains(&n) {
                return;
            }
            if let Some(p) = node_parent.get(n).copied().flatten() {
                if needed.contains(&p) {
                    visit(p, needed, node_parent, placed, ordered);
                }
            }
            placed.insert(n);
            ordered.push(n);
        }
        for &n in &needed {
            visit(n, &needed, &node_parent, &mut placed, &mut ordered);
        }
        let index_of: HashMap<usize, usize> =
            ordered.iter().enumerate().map(|(bi, &ni)| (ni, bi)).collect();

        let sample_vec3 = |track: &[(f32, Vec3)], t: f32| -> Vec3 {
            if track.len() == 1 || t <= track[0].0 {
                return track[0].1;
            }
            let last = track[track.len() - 1];
            if t >= last.0 {
                return last.1;
            }
            for w in track.windows(2) {
                if t >= w[0].0 && t <= w[1].0 {
                    let span = (w[1].0 - w[0].0).max(1e-6);
                    let a = ((t - w[0].0) / span).clamp(0.0, 1.0);
                    return w[0].1.lerp(w[1].1, a);
                }
            }
            last.1
        };
        let sample_quat = |track: &[(f32, Quat)], t: f32| -> Quat {
            if track.len() == 1 || t <= track[0].0 {
                return track[0].1;
            }
            let last = track[track.len() - 1];
            if t >= last.0 {
                return last.1;
            }
            for w in track.windows(2) {
                if t >= w[0].0 && t <= w[1].0 {
                    let span = (w[1].0 - w[0].0).max(1e-6);
                    let a = ((t - w[0].0) / span).clamp(0.0, 1.0);
                    return w[0].1.slerp(w[1].1, a);
                }
            }
            last.1
        };

        let mut bones = Vec::with_capacity(ordered.len());
        for &ni in &ordered {
            let node = &nodes[ni];
            let (rest_t, rest_r) = gltf_node_rest_tr(node);
            let rest_r_inv = rest_r.inverse();
            let name = node
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("Bone_{ni}"));
            let parent = node_parent
                .get(ni)
                .copied()
                .flatten()
                .and_then(|p| index_of.get(&p).copied());
            let mut poses = Vec::with_capacity(times.len());
            for &t in &times {
                let tf = t as f32;
                let cur_t = t_tracks.get(&ni).map(|tr| sample_vec3(tr, tf)).unwrap_or(rest_t);
                let cur_r = r_tracks.get(&ni).map(|tr| sample_quat(tr, tf)).unwrap_or(rest_r);
                let delta_p = (cur_t - rest_t) * GLTF_STUDS_PER_METER;
                let delta_r = (rest_r_inv * cur_r).normalize();
                let m3 = glam::DMat3::from_quat(glam::DQuat::from_xyzw(
                    delta_r.x as f64,
                    delta_r.y as f64,
                    delta_r.z as f64,
                    delta_r.w as f64,
                ));
                poses.push(fbx_anim::Xf {
                    pos: glam::DVec3::new(delta_p.x as f64, delta_p.y as f64, delta_p.z as f64),
                    rot: m3,
                });
            }
            bones.push(fbx_anim::Bone { name, parent, poses });
        }

        let clip_name = anim
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if anims.len() == 1 {
                    stem.to_string()
                } else {
                    format!("{stem}_Anim{ai}")
                }
            });
        out.push(fbx_anim::Clip {
            name: clip_name,
            times,
            bones,
            lower_torso_height: None,
            file_root: false,
        });
    }
    out
}

fn parse_glb(bytes: &[u8]) -> Result<(serde_json::Value, Option<&[u8]>), String> {
    if bytes.len() < 20 || &bytes[0..4] != b"glTF" {
        return Err("GLB: invalid header".into());
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if version != 2 {
        return Err(format!("GLB: unsupported version {version}"));
    }
    let total = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let end = total.min(bytes.len());
    let mut off = 12usize;
    let mut json_chunk: Option<&[u8]> = None;
    let mut bin_chunk: Option<&[u8]> = None;
    while off + 8 <= end {
        let len = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
        let kind = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
        off += 8;
        let Some(slice) = bytes.get(off..off.saturating_add(len)) else {
            return Err("GLB: truncated chunk".into());
        };
        match kind {
            0x4E4F_534A => json_chunk = Some(slice), // JSON
            0x004E_4942 => bin_chunk = Some(slice),  // BIN
            _ => {}
        }
        off = off.saturating_add(len);
    }
    let json_bytes = json_chunk.ok_or("GLB: missing JSON chunk")?;
    let json: serde_json::Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("GLB JSON error: {e}"))?;
    Ok((json, bin_chunk))
}

fn gltf_node_matrix(node: &serde_json::Value) -> Mat4 {
    if let Some(arr) = node.get("matrix").and_then(|v| v.as_array()) {
        if arr.len() == 16 {
            let mut m = [0.0f32; 16];
            for (i, v) in arr.iter().enumerate() {
                m[i] = v.as_f64().unwrap_or(0.0) as f32;
            }
            return Mat4::from_cols_array(&m);
        }
    }
    let t = node
        .get("translation")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() == 3)
        .map(|a| {
            Vec3::new(
                a[0].as_f64().unwrap_or(0.0) as f32,
                a[1].as_f64().unwrap_or(0.0) as f32,
                a[2].as_f64().unwrap_or(0.0) as f32,
            )
        })
        .unwrap_or(Vec3::ZERO);
    let r = node
        .get("rotation")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() == 4)
        .map(|a| {
            Quat::from_xyzw(
                a[0].as_f64().unwrap_or(0.0) as f32,
                a[1].as_f64().unwrap_or(0.0) as f32,
                a[2].as_f64().unwrap_or(0.0) as f32,
                a[3].as_f64().unwrap_or(1.0) as f32,
            )
            .normalize()
        })
        .unwrap_or(Quat::IDENTITY);
    let s = node
        .get("scale")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() == 3)
        .map(|a| {
            Vec3::new(
                a[0].as_f64().unwrap_or(1.0) as f32,
                a[1].as_f64().unwrap_or(1.0) as f32,
                a[2].as_f64().unwrap_or(1.0) as f32,
            )
        })
        .unwrap_or(Vec3::ONE);
    Mat4::from_scale_rotation_translation(s, r, t)
}

fn gltf_buffer_view_slice<'a>(
    buffers: &'a [Vec<u8>],
    views: &[serde_json::Value],
    idx: usize,
) -> Option<&'a [u8]> {
    let bv = views.get(idx)?;
    let buf_idx = bv.get("buffer")?.as_u64()? as usize;
    let off = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let len = bv.get("byteLength")?.as_u64()? as usize;
    buffers.get(buf_idx)?.get(off..off.checked_add(len)?)
}

fn gltf_accessor_layout<'a>(
    buffers: &'a [Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    idx: usize,
    elem_bytes: usize,
) -> Option<(&'a [u8], usize, usize, u64)> {
    let acc = accessors.get(idx)?;
    let bv_idx = acc.get("bufferView")?.as_u64()? as usize;
    let bv = views.get(bv_idx)?;
    let slice = gltf_buffer_view_slice(buffers, views, bv_idx)?;
    let acc_off = acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let count = acc.get("count")?.as_u64()? as usize;
    let comp_type = acc.get("componentType")?.as_u64()?;
    let stride = bv
        .get("byteStride")
        .and_then(|v| v.as_u64())
        .map(|s| s as usize)
        .unwrap_or(elem_bytes)
        .max(elem_bytes);
    let data = slice.get(acc_off..)?;
    if count > 0 && (count - 1).checked_mul(stride)?.checked_add(elem_bytes)? > data.len() {
        return None;
    }
    Some((data, count, stride, comp_type))
}

fn gltf_read_vec3(
    buffers: &[Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    idx: usize,
) -> Option<Vec<Vec3>> {
    let (data, count, stride, comp_type) = gltf_accessor_layout(buffers, views, accessors, idx, 12)?;
    if comp_type != 5126 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * stride;
        let x = f32::from_le_bytes(data[o..o + 4].try_into().ok()?);
        let y = f32::from_le_bytes(data[o + 4..o + 8].try_into().ok()?);
        let z = f32::from_le_bytes(data[o + 8..o + 12].try_into().ok()?);
        out.push(Vec3::new(x, y, z));
    }
    Some(out)
}

fn gltf_read_vec2(
    buffers: &[Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    idx: usize,
) -> Option<Vec<Vec2>> {
    let acc = accessors.get(idx)?;
    let comp_type = acc.get("componentType")?.as_u64()?;
    let elem = match comp_type {
        5126 => 8, // FLOAT
        5123 => 4, // UNSIGNED_SHORT
        5121 => 2, // UNSIGNED_BYTE
        _ => return None,
    };
    let (data, count, stride, _) = gltf_accessor_layout(buffers, views, accessors, idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * stride;
        let (u, v) = match comp_type {
            5126 => (
                f32::from_le_bytes(data[o..o + 4].try_into().ok()?),
                f32::from_le_bytes(data[o + 4..o + 8].try_into().ok()?),
            ),
            5123 => (
                u16::from_le_bytes(data[o..o + 2].try_into().ok()?) as f32 / 65535.0,
                u16::from_le_bytes(data[o + 2..o + 4].try_into().ok()?) as f32 / 65535.0,
            ),
            5121 => (data[o] as f32 / 255.0, data[o + 1] as f32 / 255.0),
            _ => return None,
        };
        out.push(Vec2::new(u, v));
    }
    Some(out)
}

fn gltf_read_indices(
    buffers: &[Vec<u8>],
    views: &[serde_json::Value],
    accessors: &[serde_json::Value],
    idx: usize,
) -> Option<Vec<usize>> {
    let acc = accessors.get(idx)?;
    let comp_type = acc.get("componentType")?.as_u64()?;
    let elem = match comp_type {
        5121 => 1,
        5123 => 2,
        5125 => 4,
        _ => return None,
    };
    let (data, count, stride, _) = gltf_accessor_layout(buffers, views, accessors, idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * stride;
        let v = match comp_type {
            5121 => data[o] as usize,
            5123 => u16::from_le_bytes(data[o..o + 2].try_into().ok()?) as usize,
            5125 => u32::from_le_bytes(data[o..o + 4].try_into().ok()?) as usize,
            _ => return None,
        };
        out.push(v);
    }
    Some(out)
}

fn encode_channel_png(img: &texture::Rgba, channel: usize) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let mut gray = Vec::with_capacity(img.pixels.len());
    for px in img.pixels.chunks_exact(4) {
        let v = px[channel];
        gray.extend_from_slice(&[v, v, v, 255]);
    }
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(&gray, img.width, img.height, image::ExtendedColorType::Rgba8)
        .ok()?;
    Some(out)
}

fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn decode_data_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta.ends_with(";base64") {
        return None;
    }
    decode_base64(payload)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let v = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Images & Audio
// ---------------------------------------------------------------------------

fn import_image_dom(
    stem: &str,
    ext: &str,
    bytes: &[u8],
    target: TargetKind,
) -> Result<WeakDom, String> {
    let decoded = texture::decode(bytes)?;
    let batch = next_import_id();
    let uri = register_uri(batch, &format!("image.{ext}"), bytes.to_vec());
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    match target {
        TargetKind::GuiObject => {
            let aspect = (decoded.width as f32 / decoded.height.max(1) as f32).clamp(0.1, 10.0);
            let h = 200i32;
            let w = ((h as f32 * aspect).round() as i32).clamp(20, 800);
            dom.insert(
                root,
                InstanceBuilder::new("ImageLabel")
                    .with_name(stem.to_string())
                    .with_property("Image", Variant::ContentId(ContentId::from(uri.as_str())))
                    .with_property("ImageContent", Variant::Content(Content::from_uri(uri.as_str())))
                    .with_property("BackgroundTransparency", Variant::Float32(1.0))
                    .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, w), UDim::new(0.0, h)))),
            );
        }
        TargetKind::BasePart | TargetKind::Workspace => {
            dom.insert(
                root,
                InstanceBuilder::new("Decal")
                    .with_name(stem.to_string())
                    .with_property("Face", Variant::Enum(Enum::from_u32(5))) // Front (Roblox default)
                    .with_property("Texture", Variant::ContentId(ContentId::from(uri.as_str())))
                    .with_property("TextureContent", Variant::Content(Content::from_uri(uri.as_str()))),
            );
        }
    }
    Ok(dom)
}

fn is_audio_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS")
        || bytes.starts_with(b"fLaC")
        || (bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE")
        || bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)
}

fn import_audio_dom(stem: &str, ext: &str, bytes: &[u8]) -> Result<WeakDom, String> {
    if !is_audio_magic(bytes) {
        return Err(format!("{stem}.{ext}: unrecognised audio format (expected MP3, OGG, WAV, or FLAC)"));
    }
    let batch = next_import_id();
    let uri = register_uri(batch, &format!("sound.{ext}"), bytes.to_vec());
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        InstanceBuilder::new("Sound")
            .with_name(stem.to_string())
            .with_property("SoundId", Variant::ContentId(ContentId::from(uri.as_str())))
            .with_property("AudioContent", Variant::Content(Content::from_uri(uri.as_str()))),
    );
    Ok(dom)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn bounds_of(positions: &[Vec3]) -> (Vec3, Vec3) {
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for &p in positions {
        lo = lo.min(p);
        hi = hi.max(p);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (Vec3::ZERO, Vec3::ONE);
    }
    ((hi + lo) * 0.5, (hi - lo).max(Vec3::splat(0.001)))
}

fn mesh_part_builder(
    name: &str,
    mesh_uri: &str,
    tex_uri: Option<&str>,
    centre: Vec3,
    size: Vec3,
    color: [f32; 3],
    transparency: f32,
) -> InstanceBuilder {
    let mut b = InstanceBuilder::new("MeshPart")
        .with_name(name.to_string())
        .with_property("MeshId", Variant::ContentId(ContentId::from(mesh_uri)))
        .with_property("MeshContent", Variant::Content(Content::from_uri(mesh_uri)))
        .with_property("Size", Variant::Vector3(Vector3::new(size.x, size.y, size.z)))
        .with_property("InitialSize", Variant::Vector3(Vector3::new(size.x, size.y, size.z)))
        .with_property("MeshSize", Variant::Vector3(Vector3::new(size.x, size.y, size.z)))
        .with_property(
            "CFrame",
            Variant::CFrame(CFrame::new(
                Vector3::new(centre.x, centre.y, centre.z),
                Matrix3::identity(),
            )),
        )
        .with_property("Color", Variant::Color3(Color3::new(color[0], color[1], color[2])))
        .with_property("Transparency", Variant::Float32(transparency.clamp(0.0, 1.0)))
        .with_property("Anchored", Variant::Bool(true));
    if let Some(t) = tex_uri {
        b = b
            .with_property("TextureID", Variant::ContentId(ContentId::from(t)))
            .with_property("TextureContent", Variant::Content(Content::from_uri(t)));
    }
    b
}

fn read_sibling_file(base_dir: Option<&Path>, raw_rel: &str) -> Option<Vec<u8>> {
    let dir = base_dir?;
    let clean = raw_rel.trim().replace('\\', "/");
    if clean.is_empty() || clean.starts_with('/') || clean.contains("://") {
        return None;
    }
    let rel = Path::new(&clean);
    // Direct relative path (no parent traversal) or filename fallback inside base_dir.
    if rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))
    {
        if let Ok(b) = std::fs::read(dir.join(rel)) {
            if !b.is_empty() {
                return Some(b);
            }
        }
    }
    let fname = rel.file_name()?;
    std::fs::read(dir.join(fname)).ok().filter(|b| !b.is_empty())
}

// ---------------------------------------------------------------------------
// Raw asset export helpers (Sound audio, Decal/Image textures, .mesh, Animation)
// ---------------------------------------------------------------------------

/// Describes an instance's primary embedded/referenced asset file that can be
/// exported directly (e.g. `.ogg`/`.mp3`/`.wav`, `.png`/`.jpg`, `.mesh`, `.rbxm`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportableAsset {
    pub property: &'static str,
    pub menu_label: &'static str,
    pub uri: String,
    pub stem: String,
    pub default_ext: &'static str,
    pub unwrap_decal: bool,
}

/// Detects the file extension (without dot) from raw asset bytes.
pub fn detect_asset_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("jpg");
    }
    if bytes.starts_with(b"DDS ") {
        return Some("dds");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("wav");
    }
    if bytes.starts_with(b"\x1a\x45\xdf\xa3") && bytes.windows(4).take(64).any(|w| w == b"webm") {
        return Some("webm");
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        return Some("mp4");
    }
    if bytes.starts_with(b"OggS") {
        return Some("ogg");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("flac");
    }
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)
    {
        return Some("mp3");
    }
    if bytes.starts_with(b"<roblox!") {
        return Some("rbxm");
    }
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if trimmed.starts_with(b"<roblox") {
        return Some("rbxmx");
    }
    // Local OBJ imports keep the original text, including comments and material lines.
    let prefix = &bytes[..bytes.len().min(8192)];
    if prefix.split(|&b| b == b'\n').any(|line| line.starts_with(b"v ") || line.starts_with(b"v\t"))
        && std::str::from_utf8(prefix).is_ok()
    {
        return Some("obj");
    }
    if bytes.starts_with(b"version ") {
        return Some("mesh");
    }
    if bytes.starts_with(b"glTF") {
        return Some("glb");
    }
    if texture::is_bmp(bytes) {
        return Some("bmp");
    }
    if texture::is_tga(bytes) {
        return Some("tga");
    }
    None
}

/// Available source files, with legacy and Content aliases grouped into one choice.
pub fn exportable_assets_of(doc: &doc::Document, r: Ref) -> Vec<ExportableAsset> {
    let mut files = Vec::new();
    let Some(inst) = doc.dom.get_by_ref(r) else { return files };
    let class = inst.class.as_str();
    let mut add = |label, ext, image, keys: &'static [&'static str]| {
        let Some(uri) = keys.iter().find_map(|key| {
            doc::content_string(inst.properties.get(&doc::key(key)).cloned())
        }) else { return };
        let mut stem: String = inst.name.trim().chars().take(100)
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        if stem.is_empty() { stem = class.to_owned(); }
        files.push(ExportableAsset {
            menu_label: label, uri, stem, default_ext: ext, unwrap_decal: image, property: keys[0],
        });
    };
    macro_rules! image {
        ($label:literal, $($key:literal),+) => {
            add(concat!("Export ", $label, "…"), "png", true, &[$($key),+])
        };
    }
    match class {
        "Sound" => add("Export Audio…", "ogg", false, &["SoundId", "AudioContent"]),
        "AudioPlayer" => add("Export Audio…", "ogg", false, &["Asset", "AudioContent", "AssetId"]),
        "Animation" => add("Export Animation…", "rbxm", false, &["AnimationId", "AnimationContent"]),
        "VideoFrame" => add("Export Video…", "mp4", false, &["Video", "VideoContent"]),
        "MeshPart" | "SpecialMesh" | "FileMesh" | "CharacterMesh" => {
            add("Export Raw Mesh…", "mesh", false, &["MeshId", "MeshContent"]);
            if class == "CharacterMesh" {
                image!("Base Texture", "BaseTextureContent");
                image!("Overlay Texture", "OverlayTextureContent");
            } else {
                image!("Mesh Texture", "TextureID", "TextureId", "TextureContent");
            }
        }
        "Decal" | "Texture" | "SurfaceAppearance" | "MaterialVariant" => {
            if matches!(class, "Decal" | "Texture") {
                image!("Image", "Texture", "TextureContent", "ColorMap", "ColorMapContent");
            } else {
                image!("Color Map", "ColorMap", "ColorMapContent");
            }
            image!("Normal Map", "NormalMap", "NormalMapContent");
            image!("Metalness Map", "MetalnessMap", "MetalnessMapContent");
            image!("Roughness Map", "RoughnessMap", "RoughnessMapContent");
            image!("Emissive Mask", "EmissiveMaskContent");
        }
        "ImageLabel" | "ImageButton" => {
            image!("Image", "Image", "ImageContent");
            if class == "ImageButton" {
                image!("Hover Image", "HoverImage", "HoverImageContent");
                image!("Pressed Image", "PressedImage", "PressedImageContent");
            }
        }
        "ParticleEmitter" | "Beam" | "Trail" => image!("Texture", "Texture", "TextureContent"),
        "Shirt" => image!("Shirt Template", "ShirtTemplate", "ShirtTemplateContent"),
        "Pants" => image!("Pants Template", "PantsTemplate", "PantsTemplateContent"),
        "ShirtGraphic" => image!("Graphic", "Graphic", "TextureContent"),
        "Sky" => {
            image!("Sky Back", "SkyboxBk", "SkyboxBackContent");
            image!("Sky Down", "SkyboxDn", "SkyboxDownContent");
            image!("Sky Front", "SkyboxFt", "SkyboxFrontContent");
            image!("Sky Left", "SkyboxLf", "SkyboxLeftContent");
            image!("Sky Right", "SkyboxRt", "SkyboxRightContent");
            image!("Sky Up", "SkyboxUp", "SkyboxUpContent");
            image!("Sun", "SunTextureId", "SunTextureContent");
            image!("Moon", "MoonTextureId", "MoonTextureContent");
        }
        _ => {}
    }
    if files.len() > 1 {
        for file in &mut files {
            file.stem.push('_');
            file.stem.push_str(file.property);
        }
    }
    files
}

pub fn exportable_asset_of(doc: &doc::Document, r: Ref) -> Option<ExportableAsset> {
    exportable_assets_of(doc, r).into_iter().next()
}

/// Resolves the raw bytes for an exportable asset URI. When `unwrap_decal` is
/// true, Roblox Decal/Texture XML or binary wrapper documents are followed to
/// the underlying image bytes. When `fetch_remote` is true (native background
/// thread), uncached `rbxassetid://` assets are downloaded if online.
pub fn resolve_exportable_asset_bytes(
    uri: &str,
    doc_dir: Option<&Path>,
    unwrap_decal: bool,
    fetch_remote: bool,
) -> Result<Vec<u8>, String> {
    resolve_asset(uri, doc_dir, unwrap_decal, fetch_remote, false)
}

/// Batch export follows references the user did not individually select. Apply
/// the local content restrictions to every hop, including decal redirects.
pub fn resolve_bundle_asset(
    asset: &ExportableAsset, doc_dir: Option<&Path>,
) -> Result<Vec<u8>, String> {
    resolve_asset(&asset.uri, doc_dir, asset.unwrap_decal, cfg!(not(target_arch = "wasm32")), true)
}

fn resolve_asset(
    uri: &str, doc_dir: Option<&Path>, unwrap_decal: bool, fetch_remote: bool, batch: bool,
) -> Result<Vec<u8>, String> {
    let fetch_one = |u: &str| -> Result<std::sync::Arc<Vec<u8>>, String> {
        if !assets::place_content_ok(u) || (batch && !assets::place_content_allowed(u, true)) {
            return Err(format!("Asset access denied: {u}"));
        }
        if let Some(b) = assets::generated(u) {
            return Ok(b);
        }
        if let Some(b) = crate::studio_vfs::read_uri(u) {
            return Ok(b);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(b) = assets::cached_bytes(u, doc_dir) {
            return Ok(std::sync::Arc::new(b));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (doc_dir, fetch_remote);
        if let Some(a) = assets::asset_ref(u) {
            if let Some(b) = crate::studio_vfs::read_rbx_asset(a.id) {
                return Ok(b);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if fetch_remote && !assets::offline() {
                if a.version.is_some() {
                    return Err(format!("Versioned asset is not cached: {u}"));
                }
                return assets::public_cached(a.id)
                    .map_err(|e| format!("Could not download {u}: {e}"));
            }
            return Err(format!("Asset is not cached locally yet: {u}"));
        }
        Err(format!("Could not read asset: {u}"))
    };

    if unwrap_decal {
        let resolved = assets::TextureResolver::default()
            .resolve(uri, |u| match fetch_one(u) {
                Ok(b) => assets::Fetch::Ready(b),
                Err(e) => assets::Fetch::Unavailable(e),
            })
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Texture is still loading: {uri}"))?;
        Ok((*resolved).clone())
    } else {
        Ok((*fetch_one(uri)?).clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_obj_mesh_as_meshpart() {
        let obj = b"v 0 0 0\nv 2 0 0\nv 0 4 0\nvt 0 0\nvt 1 0\nvt 0 1\nf 1/1 2/2 3/3\n";
        let dom = import_local_bytes("Triangle.obj", obj, None, TargetKind::Workspace).unwrap();
        let mp = dom.descendants().find(|i| i.class == "MeshPart").expect("MeshPart");
        assert_eq!(mp.name, "Triangle");
        let uri = doc::content_string(mp.properties.get(&"MeshId".into()).cloned()).unwrap();
        assert!(uri.starts_with("rbxtemp://rustudio/import/"));
        assert!(assets::generated(&uri).is_some());
    }

    #[test]
    fn imports_glb_with_embedded_texture() {
        // Minimal 1-triangle GLB with embedded 1x1 PNG baseColorTexture.
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([120, 40, 220, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 0.28, 0.0, 0.0, 0.0, 0.56, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let uv_off = bin.len();
        for f in [0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let img_off = bin.len();
        bin.extend_from_slice(&png);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "Cape", "mesh": 0}],
            "meshes": [{"name": "CapeMesh", "primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "material": 0
            }]}],
            "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
            "textures": [{"source": 0}],
            "images": [{"bufferView": 2, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": uv_off},
                {"buffer": 0, "byteOffset": uv_off, "byteLength": img_off - uv_off},
                {"buffer": 0, "byteOffset": img_off, "byteLength": png.len()}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);

        let dom = import_local_bytes("Cape.glb", &glb, None, TargetKind::Workspace).unwrap();
        let mp = dom.descendants().find(|i| i.class == "MeshPart").expect("MeshPart");
        let mesh_uri = doc::content_string(mp.properties.get(&"MeshId".into()).cloned()).unwrap();
        let tex_uri = doc::content_string(mp.properties.get(&"TextureID".into()).cloned()).unwrap();
        assert!(assets::generated(&mesh_uri).is_some());
        assert!(assets::generated(&tex_uri).is_some());
        let Variant::Vector3(sz) = mp.properties.get(&"Size".into()).unwrap() else { panic!() };
        assert!((sz.x - 1.0).abs() < 1e-3 && (sz.y - 2.0).abs() < 1e-3, "size={sz:?}");
    }

    #[test]
    fn imports_image_and_audio_locally() {
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let dom = import_local_bytes("Banner.png", &png, None, TargetKind::Workspace).unwrap();
        let top: Vec<_> = dom.root().children().iter().filter_map(|&r| dom.get_by_ref(r)).collect();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].class, "Decal");
        let tex = doc::content_string(top[0].properties.get(&"Texture".into()).cloned()).unwrap();
        assert!(assets::generated(&tex).is_some());

        // Minimal valid WAV header.
        let mut wav = b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec();
        wav.extend_from_slice(&[0u8; 32]);
        let sdom = import_local_bytes("Click.wav", &wav, None, TargetKind::Workspace).unwrap();
        let snd = sdom.descendants().find(|i| i.class == "Sound").expect("Sound");
        let sid = doc::content_string(snd.properties.get(&"SoundId".into()).cloned()).unwrap();
        assert!(assets::generated(&sid).is_some());
        assert_eq!(detect_asset_extension(&wav), Some("wav"));
        assert_eq!(detect_asset_extension(&png), Some("png"));
        let resolved = resolve_exportable_asset_bytes(&sid, None, false, false).unwrap();
        assert_eq!(resolved, wav);
    }

    #[test]
    fn imports_glb_animation_as_keyframe_sequence() {
        let mut bin = Vec::new();
        // Accessor 0: 2 scalar timestamps [0.0, 0.5]
        for f in [0.0f32, 0.5] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let rot_off = bin.len();
        // Accessor 1: 2 rotation quaternions (identity, 90deg around Y)
        let q1 = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        for q in [Quat::IDENTITY, q1] {
            for f in [q.x, q.y, q.z, q.w] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "nodes": [
                {"name": "HumanoidRootPart", "children": [1]},
                {"name": "UpperTorso"}
            ],
            "animations": [{
                "name": "Wave",
                "samplers": [{"input": 0, "output": 1, "interpolation": "LINEAR"}],
                "channels": [{"sampler": 0, "target": {"node": 1, "path": "rotation"}}]
            }],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 2, "type": "SCALAR"},
                {"bufferView": 1, "componentType": 5126, "count": 2, "type": "VEC4"}
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": rot_off},
                {"buffer": 0, "byteOffset": rot_off, "byteLength": bin.len() - rot_off}
            ],
            "buffers": [{"byteLength": bin.len()}]
        });
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb = Vec::with_capacity(total);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        glb.extend_from_slice(&bin);

        let dom = import_local_bytes("Wave.glb", &glb, None, TargetKind::Workspace).unwrap();
        let ks = dom
            .descendants()
            .find(|i| i.class == "KeyframeSequence")
            .expect("KeyframeSequence");
        assert_eq!(ks.name, "Wave");
        let keyframes: Vec<_> = ks
            .children()
            .iter()
            .filter_map(|&c| dom.get_by_ref(c))
            .filter(|i| i.class == "Keyframe")
            .collect();
        assert_eq!(keyframes.len(), 2);
        let poses: Vec<_> = dom
            .descendants()
            .filter(|i| i.class == "Pose" && i.name == "UpperTorso")
            .collect();
        assert_eq!(poses.len(), 2);
    }

    #[test]
    fn serialize_db_repairs_broken_migrations_and_encodes_decal_colormap() {
        use rbx_reflection::{PropertyKind, PropertySerialization};
        let db = doc::serialize_db();
        for (cname, c) in &db.classes {
            for (pname, p) in &c.properties {
                if let PropertyKind::Canonical {
                    serialization: PropertySerialization::Migrate(m),
                } = &p.kind
                {
                    for &target in m.new_property_names() {
                        let td = c.properties.get(target).unwrap_or_else(|| {
                            panic!("{cname}.{pname} migrates to missing {target}")
                        });
                        let ok = match &td.kind {
                            PropertyKind::Canonical { serialization } => {
                                !matches!(serialization, PropertySerialization::DoesNotSerialize)
                            }
                            PropertyKind::Alias { alias_for } => {
                                c.properties.get(alias_for).is_some_and(|ad| match &ad.kind {
                                    PropertyKind::Canonical { serialization } => {
                                        !matches!(serialization, PropertySerialization::DoesNotSerialize)
                                    }
                                    _ => false,
                                })
                            }
                            _ => false,
                        };
                        assert!(ok, "{cname}.{pname} migrates to non-serializing {target}");
                    }
                }
            }
        }

        // Regression test: cutting/copying/saving a Decal (with Texture or ColorMap)
        // used to panic inside rbx_binary ("migration target property descriptors should serialize").
        let mut d = doc::Document::new_place();
        let ws = d.default_parent();
        let decal = d.insert(
            ws,
            InstanceBuilder::new("Decal")
                .with_name("Logo")
                .with_property("Texture", Variant::ContentId(ContentId::from("rbxassetid://123")))
                .with_property("TextureContent", Variant::Content(Content::from_uri("rbxassetid://123"))),
        );
        let bytes = d.encode(&[decal], false).expect("encode Decal with Texture");
        assert!(bytes.starts_with(b"<roblox!"));
        let back = doc::Document::decode(&bytes).expect("decode Decal back");
        let back_decal = back.descendants().find(|i| i.class == "Decal").expect("Decal");
        let uri = doc::content_string(back_decal.properties.get(&"ColorMapContent".into()).cloned())
            .or_else(|| doc::content_string(back_decal.properties.get(&"TextureContent".into()).cloned()))
            .or_else(|| doc::content_string(back_decal.properties.get(&"Texture".into()).cloned()));
        assert_eq!(uri.as_deref(), Some("rbxassetid://123"));
    }
}
